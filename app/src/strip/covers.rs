//! Covers of what is playing, for `image` blocks.
//!
//! [`Covers::put`] keeps a cover's bytes; the first [`Covers::get`] in a size
//! has a worker thread decode them with Windows' own decoders. The strip
//! thread never waits for that: it draws the `music` icon until `notify`
//! says that the cover is ready.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};

use windows::Win32::Foundation::E_INVALIDARG;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnDemand, WICRect,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};

use crate::strip::image::Notify;
use crate::strip::render::Bitmap;

/// Largest cover accepted, in bytes.
pub const MAX_COVER_BYTES: usize = 5 * 1024 * 1024;
/// Largest cover side accepted, in pixels.
pub const MAX_COVER_SIDE: u32 = 4096;

/// A cover in one size: `None` while the worker decodes it, `Some(None)`
/// when that failed.
type Decoded = Option<Option<Arc<Bitmap>>>;

struct Cover {
    bytes: Arc<Vec<u8>>,
    /// By size in pixels.
    sizes: HashMap<u32, Decoded>,
}

/// One cover to decode, for the worker.
struct Job {
    id: String,
    bytes: Arc<Vec<u8>>,
    size_px: u32,
}

#[derive(Default)]
struct Shared {
    covers: Mutex<HashMap<String, Cover>>,
    /// Covers were finished since the last `poll`.
    finished: AtomicBool,
}

impl Shared {
    fn covers(&self) -> MutexGuard<'_, HashMap<String, Cover>> {
        self.covers.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// Covers by id, decoded on their own thread. The thread ends with the store.
pub struct Covers {
    shared: Arc<Shared>,
    jobs: Sender<Job>,
}

impl Covers {
    /// `notify` runs on the worker after each finished cover.
    pub fn new(notify: Notify) -> Arc<Covers> {
        let shared = Arc::new(Shared::default());
        let (jobs, rx) = mpsc::channel();
        let theirs = shared.clone();
        let spawned = std::thread::Builder::new()
            .name("covers".into())
            .spawn(move || run_worker(&rx, &theirs, &notify));
        if let Err(e) = spawned {
            log::warn!("cannot start the cover thread: {e}");
        }
        Arc::new(Covers { shared, jobs })
    }

    /// Keeps a cover. Too many bytes count as no cover. A known id is left
    /// as it is.
    pub fn put(&self, id: &str, bytes: Vec<u8>) {
        if bytes.len() > MAX_COVER_BYTES {
            log::debug!("a cover of {} bytes is too large", bytes.len());
            return;
        }
        self.shared
            .covers()
            .entry(id.to_string())
            .or_insert_with(|| Cover {
                bytes: Arc::new(bytes),
                sizes: HashMap::new(),
            });
    }

    #[cfg(test)]
    pub fn has(&self, id: &str) -> bool {
        self.shared.covers().contains_key(id)
    }

    /// Forgets every cover that is not in `ids`.
    pub fn keep(&self, ids: &[String]) {
        self.shared.covers().retain(|id, _| ids.contains(id));
    }

    /// The cover as a square of `size_px` pixels. Never waits. `None` while
    /// decoding, for a broken cover and for an unknown id.
    pub fn get(&self, id: &str, size_px: u32) -> Option<Arc<Bitmap>> {
        let mut covers = self.shared.covers();
        let cover = covers.get_mut(id)?;
        if let Some(decoded) = cover.sizes.get(&size_px) {
            return decoded.clone().flatten();
        }
        cover.sizes.insert(size_px, None);
        // Fails only without a worker, and then there are no covers.
        let _ = self.jobs.send(Job {
            id: id.to_string(),
            bytes: cover.bytes.clone(),
            size_px,
        });
        None
    }

    /// True once after covers were finished.
    pub fn poll(&self) -> bool {
        self.shared.finished.swap(false, Ordering::AcqRel)
    }
}

/// COM on this thread, until dropped.
struct Com;

impl Com {
    fn start() -> windows::core::Result<Com> {
        // SAFETY: thread-level COM setup, paired with CoUninitialize on drop.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
        Ok(Com)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: pairs the successful CoInitializeEx in `start`.
        unsafe { CoUninitialize() };
    }
}

fn run_worker(jobs: &Receiver<Job>, shared: &Shared, notify: &Notify) {
    let _com = Com::start()
        .inspect_err(|e| log::warn!("cover thread: COM init failed: {e}"))
        .ok();
    while let Ok(job) = jobs.recv() {
        let bitmap = decode(&job.bytes, job.size_px)
            .inspect_err(|e| log::debug!("cannot decode a cover: {e}"))
            .ok()
            .map(Arc::new);
        {
            let mut covers = shared.covers();
            // Forgotten meanwhile, or put again as another one.
            let Some(cover) = covers
                .get_mut(&job.id)
                .filter(|c| Arc::ptr_eq(&c.bytes, &job.bytes))
            else {
                continue;
            };
            cover.sizes.insert(job.size_px, Some(bitmap));
        }
        shared.finished.store(true, Ordering::Release);
        notify();
    }
}

/// Decodes an image into a square of `size_px` pixels, premultiplied and
/// cropped to the middle. Needs COM on the calling thread.
fn decode(bytes: &[u8], size_px: u32) -> windows::core::Result<Bitmap> {
    // SAFETY: COM calls with valid arguments. `bytes` outlives the stream and
    // everything that reads from it, all of which end with this function.
    unsafe {
        let wic: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let stream = wic.CreateStream()?;
        stream.InitializeFromMemory(bytes)?;
        let frame = wic
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?
            .GetFrame(0)?;

        let (mut w, mut h) = (0, 0);
        frame.GetSize(&mut w, &mut h)?;
        if w == 0 || h == 0 || w > MAX_COVER_SIDE || h > MAX_COVER_SIDE {
            return Err(E_INVALIDARG.into());
        }
        let side = w.min(h);
        let middle = wic.CreateBitmapClipper()?;
        middle.Initialize(
            &frame,
            &WICRect {
                X: ((w - side) / 2) as i32,
                Y: ((h - side) / 2) as i32,
                Width: side as i32,
                Height: side as i32,
            },
        )?;
        // Before scaling: colors of see-through pixels must not bleed into
        // their neighbors, and pixels of a palette cannot be mixed.
        let bgra = wic.CreateFormatConverter()?;
        bgra.Initialize(
            &middle,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        let scaled = wic.CreateBitmapScaler()?;
        scaled.Initialize(&bgra, size_px, size_px, WICBitmapInterpolationModeFant)?;

        let stride = size_px * 4;
        let mut pixels = vec![0; (stride * size_px) as usize];
        scaled.CopyPixels(std::ptr::null(), stride, &mut pixels)?;
        Ok(Bitmap {
            width: size_px as i32,
            height: size_px as i32,
            pixels,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    const RED: [u8; 4] = [255, 0, 0, 255];
    const GREEN: [u8; 4] = [0, 255, 0, 255];

    /// A PNG with the color `at` gives for each column.
    fn png(w: u32, h: u32, at: impl Fn(u32) -> [u8; 4]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, w, h);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut wr = enc.write_header().unwrap();
            let data: Vec<u8> = (0..w * h).flat_map(|i| at(i % w)).collect();
            wr.write_image_data(&data).unwrap();
        }
        out
    }

    /// A store, and what receives a message after each finished cover.
    fn store() -> (Arc<Covers>, mpsc::Receiver<()>) {
        let (tx, rx) = mpsc::channel();
        let covers = Covers::new(Arc::new(move || {
            let _ = tx.send(());
        }));
        (covers, rx)
    }

    /// `get`, waiting for the worker once.
    fn get_wait(covers: &Covers, done: &mpsc::Receiver<()>, id: &str) -> Option<Arc<Bitmap>> {
        assert!(covers.get(id, 32).is_none());
        let _ = done.recv_timeout(Duration::from_secs(10));
        covers.get(id, 32)
    }

    #[test]
    fn a_cover_is_scaled_to_a_square() {
        let _com = Com::start().unwrap();
        let b = decode(&png(300, 300, |_| RED), 32).unwrap();
        assert_eq!((b.width, b.height, b.pixels.len()), (32, 32, 32 * 32 * 4));
        // BGRA.
        assert!(b.pixels.chunks(4).all(|p| p == [0, 0, 255, 255]));
    }

    #[test]
    fn a_wide_cover_is_cropped_to_its_middle() {
        let _com = Com::start().unwrap();
        let wide = png(
            336,
            188,
            |x| if (74..262).contains(&x) { GREEN } else { RED },
        );
        let b = decode(&wide, 32).unwrap();
        assert_eq!((b.width, b.height), (32, 32));
        for row in b.pixels.chunks(32 * 4) {
            assert!(row[4..31 * 4].chunks(4).all(|p| p == [0, 255, 0, 255]));
        }
    }

    #[test]
    fn a_see_through_cover_is_premultiplied() {
        let _com = Com::start().unwrap();
        let b = decode(&png(64, 64, |_| [255, 255, 255, 128]), 32).unwrap();
        assert!(b.pixels.chunks(4).all(|p| p == [128, 128, 128, 128]));
    }

    #[test]
    fn a_cover_with_a_palette_is_scaled() {
        let _com = Com::start().unwrap();
        let mut bytes = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut bytes, 64, 64);
            enc.set_color(png::ColorType::Indexed);
            enc.set_palette(vec![255, 0, 0, 0, 0, 255]);
            let mut w = enc.write_header().unwrap();
            // Red and blue columns, which mix when scaled down.
            w.write_image_data(&[0, 1].repeat(32 * 64)).unwrap();
        }
        let b = decode(&bytes, 32).unwrap();
        for p in b.pixels.chunks(4) {
            assert!(p[0].abs_diff(128) < 3 && p[1] == 0 && p[2].abs_diff(128) < 3);
        }
    }

    #[test]
    fn broken_and_huge_covers_are_none() {
        let _com = Com::start().unwrap();
        assert!(decode(&[7; 1000], 32).is_err());
        assert!(decode(&[], 32).is_err());
        assert!(decode(&png(4097, 1, |_| RED), 32).is_err());
        assert!(decode(&png(4096, 1, |_| RED), 32).is_ok());

        let (covers, done) = store();
        covers.put("broken", vec![7; 1000]);
        assert!(get_wait(&covers, &done, "broken").is_none());
        // It is not tried again.
        assert!(done.recv_timeout(Duration::from_millis(100)).is_err());
        // A good cover, but with too many bytes.
        let mut big = png(8, 8, |_| RED);
        big.resize(MAX_COVER_BYTES, 0);
        covers.put("fits", big.clone());
        assert!(get_wait(&covers, &done, "fits").is_some());
        big.push(0);
        covers.put("big", big);
        assert!(covers.get("big", 32).is_none());
        assert!(done.recv_timeout(Duration::from_millis(100)).is_err());
    }

    #[test]
    fn get_never_waits() {
        let (covers, done) = store();
        assert!(covers.get("a", 32).is_none());
        covers.put("a", png(2000, 2000, |_| RED));
        let t = Instant::now();
        assert!(covers.get("a", 32).is_none());
        assert!(t.elapsed() < Duration::from_millis(5), "{:?}", t.elapsed());
        done.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(covers.get("a", 32).unwrap().width, 32);
        assert!(covers.poll());
        assert!(!covers.poll());
        // A known id stays as it is.
        covers.put("a", vec![7; 10]);
        assert!(covers.get("a", 32).is_some());
    }

    #[test]
    fn keep_forgets_the_rest() {
        let (covers, done) = store();
        for id in ["a", "b"] {
            covers.put(id, png(8, 8, |_| RED));
            covers.get(id, 32);
            done.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        covers.keep(&["b".to_string()]);
        assert!(covers.get("a", 32).is_none());
        assert!(covers.get("b", 32).is_some());
        // It can come back, as another cover.
        covers.put("a", png(8, 8, |_| GREEN));
        let b = get_wait(&covers, &done, "a").unwrap();
        assert_eq!(b.pixels[..4], [0, 255, 0, 255]);
    }
}
