//! Where the things that move by themselves are at a moment, and when that
//! next changes by a pixel, so the strip redraws only then.
//! No Win32 calls here; text measurement is injected through [`Measure`].

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::display::{Block, Frame};
use crate::strip::layout::{block_width, Measure};
use crate::strip::model::StripModel;

/// Redraws for motion never follow each other faster than this.
pub const MIN_STEP: Duration = Duration::from_millis(33);
/// Part of a pixel that floating point may be off.
const PIXEL_SLACK: f64 = 1e-6;

/// The value of a bar `elapsed` after its run.
pub fn bar_value(value: f64, per_second: f64, elapsed: Duration) -> f64 {
    (value + per_second * elapsed.as_secs_f64()).clamp(0.0, 1.0)
}

/// The last whole pixel a bar `width` pixels wide passed.
fn bar_pixel(value: f64, per_second: f64, width: f64) -> i32 {
    let at = value * width;
    if per_second < 0.0 || value >= 1.0 {
        (at - PIXEL_SLACK).ceil() as i32
    } else {
        (at + PIXEL_SLACK).floor() as i32
    }
}

/// Time until `bar_pixel` changes; `None` at the end of the bar.
fn bar_wait(value: f64, per_second: f64, width: f64) -> Option<Duration> {
    let at = value * width;
    let pixel = f64::from(bar_pixel(value, per_second, width));
    let distance = if per_second > 0.0 {
        (pixel + 1.0).min(width) - at
    } else {
        at - (pixel - 1.0).max(0.0)
    };
    let done = (per_second > 0.0 && value >= 1.0) || (per_second < 0.0 && value <= 0.0);
    if done || per_second == 0.0 || width <= 0.0 {
        return None;
    }
    let secs = distance / (per_second.abs() * width);
    // Too slow for a `Duration`: never, as far as anyone can tell.
    Some(Duration::try_from_secs_f64(secs).unwrap_or(Duration::MAX))
}

/// One block that moves by itself.
struct MovingBar {
    value: f64,
    per_second: f64,
    width: f64,
}

/// Where everything that moves is at one moment.
pub struct Moment<'a> {
    now: Instant,
    ran_at: &'a HashMap<String, Instant>,
}

impl<'a> Moment<'a> {
    pub fn new(model: &'a StripModel, now: Instant) -> Moment<'a> {
        Moment {
            now,
            ran_at: &model.ran_at,
        }
    }

    /// The bar's value now. Without a `ran_at` it stands still.
    pub fn bar(&self, instance_id: &str, value: f64, per_second: f64) -> f64 {
        match self.ran_at.get(instance_id) {
            Some(&t) if per_second != 0.0 => {
                bar_value(value, per_second, self.now.saturating_duration_since(t))
            }
            _ => value,
        }
    }

    /// The device pixel of every moving block, for the render keys.
    pub fn pixels(
        &self,
        instance_id: &str,
        frame: &Frame,
        scale: f32,
        m: &dyn Measure,
    ) -> Vec<i32> {
        self.moving(instance_id, frame, scale, m)
            .iter()
            .map(|b| bar_pixel(b.value, b.per_second, b.width))
            .collect()
    }

    /// Time until one of `pixels` changes; `None` when nothing moves any more.
    pub fn next_change(
        &self,
        instance_id: &str,
        frame: &Frame,
        scale: f32,
        m: &dyn Measure,
    ) -> Option<Duration> {
        self.moving(instance_id, frame, scale, m)
            .iter()
            .filter_map(|b| bar_wait(b.value, b.per_second, b.width))
            .min()
            .map(|wait| wait.max(MIN_STEP))
    }

    fn moving(
        &self,
        instance_id: &str,
        frame: &Frame,
        scale: f32,
        m: &dyn Measure,
    ) -> Vec<MovingBar> {
        let mut found = Vec::new();
        if self.ran_at.contains_key(instance_id) {
            for block in frame.blocks.iter().flat_map(parts) {
                if let Block::Bar {
                    value, per_second, ..
                } = block
                {
                    if *per_second != 0.0 {
                        found.push(MovingBar {
                            value: self.bar(instance_id, *value, *per_second),
                            per_second: *per_second,
                            width: f64::from(block_width(block, m)) * f64::from(scale),
                        });
                    }
                }
            }
        }
        found
    }
}

/// The block itself, or the two blocks of a stack.
fn parts(block: &Block) -> Vec<&Block> {
    match block {
        Block::Stack { top, bottom } => vec![top, bottom],
        b => vec![b],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::display::{Color, TextSize};

    struct Fake;
    impl Measure for Fake {
        fn text_width(&self, text: &str, _size: TextSize) -> f32 {
            text.chars().count() as f32 * 10.0
        }
    }

    fn secs(s: f64) -> Duration {
        Duration::from_secs_f64(s)
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    fn bar(value: f64, per_second: f64) -> Frame {
        Frame {
            blocks: vec![Block::Bar {
                value,
                color: Color::Default,
                width: Some(100),
                per_second,
            }],
            tooltip: None,
            key: None,
        }
    }

    /// A model that only knows that `a` ran at `t`.
    fn ran(t: Instant) -> StripModel {
        StripModel {
            ran_at: HashMap::from([("a".to_string(), t)]),
            ..StripModel::default()
        }
    }

    #[test]
    fn a_bar_moves_and_stops_at_its_ends() {
        assert!(close(bar_value(0.5, 0.01, secs(10.0)), 0.6));
        assert_eq!(bar_value(0.9, 0.01, secs(3600.0)), 1.0);
        assert_eq!(bar_value(0.1, -0.01, secs(3600.0)), 0.0);
    }

    #[test]
    fn a_bar_waits_for_its_next_pixel() {
        let t = Instant::now();
        let model = ran(t);
        let moment = Moment::new(&model, t);
        let wait = |f: &Frame, scale| moment.next_change("a", f, scale, &Fake);
        assert_eq!(wait(&bar(0.0, 0.01), 1.0), Some(secs(1.0)));
        assert_eq!(wait(&bar(0.0, 0.01), 2.0), Some(secs(0.5)));
        assert_eq!(wait(&bar(1.0, -0.01), 1.0), Some(secs(1.0)));
        assert_eq!(wait(&bar(1.0, 0.01), 1.0), None);
        assert_eq!(wait(&bar(0.0, -0.01), 1.0), None);
        assert_eq!(wait(&bar(0.5, 0.0), 1.0), None);
        assert_eq!(wait(&bar(0.0, 1.0), 1.0), Some(MIN_STEP));
        // Too slow to ever matter, and without a time to count from.
        assert!(wait(&bar(0.0, 1e-300), 1.0).is_some());
        assert_eq!(moment.next_change("b", &bar(0.0, 0.01), 1.0, &Fake), None);
        assert_eq!(moment.bar("b", 0.3, 0.01), 0.3);
    }

    #[test]
    fn the_pixel_changes_when_the_wait_is_over() {
        let t = Instant::now();
        let model = ran(t);
        let pixels =
            |f: &Frame, s: f64| Moment::new(&model, t + secs(s)).pixels("a", f, 1.0, &Fake);
        for s in 0..100 {
            let s = f64::from(s);
            let grows = bar(0.0, 0.01);
            assert_eq!(pixels(&grows, s), pixels(&grows, s + 0.9), "{s}");
            assert_ne!(pixels(&grows, s), pixels(&grows, s + 1.0), "{s}");
            let shrinks = bar(1.0, -0.01);
            assert_eq!(pixels(&shrinks, s), pixels(&shrinks, s + 0.9), "{s}");
            assert_ne!(pixels(&shrinks, s), pixels(&shrinks, s + 1.0), "{s}");
        }
        assert!(pixels(&bar(0.5, 0.0), 1.0).is_empty());
    }

    #[test]
    fn a_bar_with_a_part_of_a_pixel_ends_full() {
        let t = Instant::now();
        let model = ran(t);
        let f = bar(0.0, 0.01);
        // 125.5 pixels: the last change is the half one.
        let (scale, last) = (1.255, t + secs(99.7));
        let before = Moment::new(&model, last);
        let wait = before.next_change("a", &f, scale, &Fake).unwrap();
        let after = Moment::new(&model, last + wait + MIN_STEP * 10);
        assert_ne!(
            before.pixels("a", &f, scale, &Fake),
            after.pixels("a", &f, scale, &Fake)
        );
        assert_eq!(after.next_change("a", &f, scale, &Fake), None);
    }

    #[test]
    fn after_a_long_sleep_a_bar_is_at_its_end_and_nothing_is_due() {
        let t = Instant::now();
        let model = ran(t);
        let woken = Moment::new(&model, t + secs(8.0 * 3600.0));
        assert_eq!(woken.bar("a", 0.2, 0.004), 1.0);
        assert_eq!(woken.next_change("a", &bar(0.2, 0.004), 1.0, &Fake), None);
    }

    #[test]
    fn a_bar_in_a_stack_moves_too() {
        let t = Instant::now();
        let model = ran(t);
        let bar = bar(0.0, 0.01).blocks.remove(0);
        let ring = Block::Ring {
            value: 0.5,
            color: Color::Default,
        };
        let f = Frame {
            blocks: vec![Block::Stack {
                top: Box::new(ring),
                bottom: Box::new(bar),
            }],
            tooltip: None,
            key: None,
        };
        let moment = Moment::new(&model, t);
        assert_eq!(moment.next_change("a", &f, 1.0, &Fake), Some(secs(1.0)));
        assert_eq!(moment.pixels("a", &f, 1.0, &Fake).len(), 1);
    }
}
