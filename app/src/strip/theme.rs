//! Light and dark strip colors, following the taskbar ("system") theme.

use crate::display::Color;

/// Straight (not premultiplied) RGBA colors for the strip. Direct2D brushes
/// take straight colors and premultiply when drawing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub text: [u8; 4],
    pub muted: [u8; 4],
    pub up: [u8; 4],
    pub down: [u8; 4],
    pub warn: [u8; 4],
    pub accent: [u8; 4],
    pub bar_track: [u8; 4],
    pub hover_bg: [u8; 4],
    /// Behind the button under the pointer, on top of `hover_bg`.
    pub button_hover: [u8; 4],
    pub button_press: [u8; 4],
    /// Background of the "+N" flyout (opaque: it floats over anything).
    pub flyout_bg: [u8; 4],
    /// The flyout's 1 px border.
    pub flyout_border: [u8; 4],
}

/// 60% alpha.
const MUTED_ALPHA: u8 = 153;
/// Windows default blue, used when the colorization color is unavailable.
const FALLBACK_ACCENT: [u8; 4] = [0x00, 0x78, 0xD4, 0xFF];

pub fn palette(dark: bool, accent: [u8; 4]) -> Palette {
    if dark {
        Palette {
            text: [0xFF, 0xFF, 0xFF, 0xFF],
            muted: [0xFF, 0xFF, 0xFF, MUTED_ALPHA],
            up: [0x6C, 0xCB, 0x5F, 0xFF],
            down: [0xFF, 0x99, 0xA4, 0xFF],
            warn: [0xFC, 0xE1, 0x00, 0xFF],
            accent,
            // White at 25%.
            bar_track: [0xFF, 0xFF, 0xFF, 64],
            // White at 8%.
            hover_bg: [0xFF, 0xFF, 0xFF, 20],
            // White at 12% and 20%.
            button_hover: [0xFF, 0xFF, 0xFF, 31],
            button_press: [0xFF, 0xFF, 0xFF, 51],
            flyout_bg: [0x2C, 0x2C, 0x2C, 0xFF],
            // White at 16%.
            flyout_border: [0xFF, 0xFF, 0xFF, 41],
        }
    } else {
        Palette {
            text: [0x1A, 0x1A, 0x1A, 0xFF],
            muted: [0x1A, 0x1A, 0x1A, MUTED_ALPHA],
            up: [0x0F, 0x7B, 0x0F, 0xFF],
            down: [0xC4, 0x2B, 0x1C, 0xFF],
            warn: [0x9D, 0x5D, 0x00, 0xFF],
            accent,
            // Black at 20%.
            bar_track: [0, 0, 0, 51],
            // Black at 6%.
            hover_bg: [0, 0, 0, 15],
            // Black at 9% and 17%.
            button_hover: [0, 0, 0, 23],
            button_press: [0, 0, 0, 43],
            flyout_bg: [0xF9, 0xF9, 0xF9, 0xFF],
            // Black at 16%.
            flyout_border: [0, 0, 0, 41],
        }
    }
}

/// Whether the taskbar uses the dark theme, and the matching palette.
pub fn current() -> (bool, Palette) {
    let dark = !system_uses_light_theme();
    (dark, of_windows(dark))
}

/// The palette with the accent color that Windows has now.
pub fn of_windows(dark: bool) -> Palette {
    let shades = shades(high_contrast(), accent_palette().as_deref());
    palette(dark, accent_for(dark, accent_color(), shades.as_ref()))
}

/// The shades Windows makes of the accent color for apps, from the lightest to
/// the darkest. That accent color itself is in the middle.
type Shades = [[u8; 4]; 7];

/// The contrast WCAG asks for between parts of a control.
const MIN_CONTRAST: f32 = 3.0;

/// The accent color to draw with: one that stands out from the rest of a bar,
/// which is closer to it than the taskbar behind it. `of_frames` is the color
/// Windows gives to the frames of windows, for when there are no shades. With an
/// automatic accent color it can be another one than apps get.
fn accent_for(dark: bool, of_frames: [u8; 4], shades: Option<&Shades>) -> [u8; 4] {
    let Some([light3, light2, _, accent, dark1, dark2, dark3]) = shades else {
        return of_frames;
    };
    let options = if dark {
        // `light2` is what Windows 11 fills its own controls with.
        &[*light2, *light3][..]
    } else {
        &[*accent, *dark1, *dark2, *dark3][..]
    };
    let bar = over(palette(dark, *accent).bar_track, taskbar(dark));
    let mut best = options[0];
    for &c in options {
        if contrast(c, bar) >= MIN_CONTRAST {
            return c;
        }
        if contrast(c, bar) > contrast(best, bar) {
            best = c;
        }
    }
    best
}

/// About the color of the Windows 11 taskbar.
fn taskbar(dark: bool) -> [u8; 4] {
    if dark {
        [0x1C, 0x1C, 0x1C, 0xFF]
    } else {
        [0xEE, 0xEE, 0xEE, 0xFF]
    }
}

/// `top` drawn on the opaque color `under`.
fn over(top: [u8; 4], under: [u8; 4]) -> [u8; 4] {
    let alpha = f32::from(top[3]) / 255.0;
    let mix =
        |i: usize| (f32::from(top[i]) * alpha + f32::from(under[i]) * (1.0 - alpha)).round() as u8;
    [mix(0), mix(1), mix(2), 0xFF]
}

/// The contrast ratio of WCAG between two opaque colors, from 1 to 21.
fn contrast(a: [u8; 4], b: [u8; 4]) -> f32 {
    let luminance = |c: [u8; 4]| {
        let part = |v: u8| {
            let v = f32::from(v) / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * part(c[0]) + 0.7152 * part(c[1]) + 0.0722 * part(c[2])
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// The shades in `value`, the registry value `AccentPalette`: four bytes each,
/// red, green, blue and one without a meaning here. None in a high contrast
/// theme, which keeps the accent color, or if the value holds no shades.
fn shades(high_contrast: bool, value: Option<&[u8]>) -> Option<Shades> {
    let colors = value?.as_chunks::<4>().0.first_chunk::<7>()?;
    if high_contrast || colors.iter().all(|c| c[..3] == [0; 3]) {
        return None;
    }
    Some(colors.map(|[r, g, b, _]| [r, g, b, 0xFF]))
}

pub fn resolve(color: &Color, p: &Palette) -> [u8; 4] {
    match color {
        Color::Default => p.text,
        Color::Muted => p.muted,
        Color::Up => p.up,
        Color::Down => p.down,
        Color::Warn => p.warn,
        Color::Accent => p.accent,
        Color::Rgb(r, g, b) => [*r, *g, *b, 0xFF],
    }
}

/// Reads `SystemUsesLightTheme`; a missing value means dark (the default).
fn system_uses_light_theme() -> bool {
    use windows::core::w;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

    let mut value: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: the out pointers are valid for the duration of the call and
    // `size` matches the buffer.
    let err = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(std::ptr::from_mut(&mut value).cast()),
            Some(&mut size),
        )
    };
    err.is_ok() && value != 0
}

fn high_contrast() -> bool {
    use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
    use windows::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    };

    let size = std::mem::size_of::<HIGHCONTRASTW>() as u32;
    let mut info = HIGHCONTRASTW {
        cbSize: size,
        ..Default::default()
    };
    // SAFETY: the out pointer is valid for the call and `size` matches it.
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            size,
            Some(std::ptr::from_mut(&mut info).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    read.is_ok() && info.dwFlags.contains(HCF_HIGHCONTRASTON)
}

/// Reads `AccentPalette`, which Windows writes with the accent color. It holds
/// the same shades as `UISettings`, and can be missing.
fn accent_palette() -> Option<Vec<u8>> {
    use windows::core::w;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_BINARY};

    let mut value = vec![0u8; 64];
    let mut size = value.len() as u32;
    // SAFETY: the out pointers are valid for the duration of the call and
    // `size` matches the buffer.
    let err = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent"),
            w!("AccentPalette"),
            RRF_RT_REG_BINARY,
            None,
            Some(value.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    value.truncate(size as usize);
    err.is_ok().then_some(value)
}

fn accent_color() -> [u8; 4] {
    use windows::Win32::Graphics::Dwm::DwmGetColorizationColor;

    let mut argb: u32 = 0;
    let mut opaque = windows::core::BOOL::default();
    // SAFETY: both out pointers are valid locals.
    match unsafe { DwmGetColorizationColor(&mut argb, &mut opaque) } {
        Ok(()) => {
            let [_, r, g, b] = argb.to_be_bytes();
            [r, g, b, 0xFF]
        }
        Err(_) => FALLBACK_ACCENT,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACCENT: [u8; 4] = [0x00, 0x78, 0xD4, 0xFF];

    #[test]
    fn resolve_hex_and_semantic_colors() {
        let p = palette(true, ACCENT);
        assert_eq!(resolve(&Color::Rgb(1, 2, 3), &p), [1, 2, 3, 255]);
        assert_eq!(resolve(&Color::Default, &p), p.text);
        assert_eq!(resolve(&Color::Muted, &p), p.muted);
        assert_eq!(resolve(&Color::Up, &p), p.up);
        assert_eq!(resolve(&Color::Down, &p), p.down);
        assert_eq!(resolve(&Color::Warn, &p), p.warn);
        assert_eq!(resolve(&Color::Accent, &p), ACCENT);
    }

    #[test]
    fn dark_and_light_palettes_use_the_spec_colors() {
        let d = palette(true, ACCENT);
        assert_eq!(d.text, [0xFF, 0xFF, 0xFF, 0xFF]);
        assert_eq!(d.muted, [0xFF, 0xFF, 0xFF, 153]);
        assert_eq!(d.up, [0x6C, 0xCB, 0x5F, 0xFF]);
        assert_eq!(d.down, [0xFF, 0x99, 0xA4, 0xFF]);
        assert_eq!(d.warn, [0xFC, 0xE1, 0x00, 0xFF]);
        assert_eq!(d.hover_bg, [0xFF, 0xFF, 0xFF, 20]);
        let l = palette(false, ACCENT);
        assert_eq!(l.text, [0x1A, 0x1A, 0x1A, 0xFF]);
        assert_eq!(l.muted, [0x1A, 0x1A, 0x1A, 153]);
        assert_eq!(l.up, [0x0F, 0x7B, 0x0F, 0xFF]);
        assert_eq!(l.down, [0xC4, 0x2B, 0x1C, 0xFF]);
        assert_eq!(l.warn, [0x9D, 0x5D, 0x00, 0xFF]);
        assert_eq!(l.hover_bg, [0, 0, 0, 15]);
    }

    #[test]
    fn a_button_stands_out_more_when_pressed() {
        for dark in [true, false] {
            let p = palette(dark, ACCENT);
            assert!(p.button_hover[3] > p.hover_bg[3]);
            assert!(p.button_press[3] > p.button_hover[3]);
        }
    }

    #[test]
    fn current_does_not_panic() {
        let (dark, p) = current();
        assert_eq!(p, palette(dark, p.accent));
        assert_eq!(p.accent[3], 0xFF);
    }

    /// As Windows 11 stores them: red, green, blue and a zero.
    fn stored(shades: [u32; 7]) -> Vec<u8> {
        let mut v: Vec<u8> = shades.iter().flat_map(|c| (c << 8).to_be_bytes()).collect();
        // The eighth color is not a shade.
        v.extend([0x88, 0x17, 0x98, 0]);
        v
    }

    fn rgb(c: u32) -> [u8; 4] {
        (c << 8 | 0xFF).to_be_bytes()
    }

    /// The accent color that `palette` gets from Windows with these shades.
    fn accent(dark: bool, of_frames: u32, of_windows: [u32; 7]) -> [u8; 4] {
        let s = shades(false, Some(&stored(of_windows))).expect("shades");
        accent_for(dark, rgb(of_frames), Some(&s))
    }

    /// The shades of the default blue in Windows 11.
    const BLUE: [u32; 7] = [
        0x99EBFF, 0x4CC2FF, 0x0091F8, 0x0078D4, 0x0067C0, 0x003E92, 0x001A68,
    ];
    /// Made up: a dark green and a light yellow.
    const GREEN: [u32; 7] = [
        0xB5E3C4, 0x8CCBA0, 0x3F7D55, 0x0F3D20, 0x0C321A, 0x082413, 0x04140A,
    ];
    const YELLOW: [u32; 7] = [
        0xFFF9D6, 0xFFF2A8, 0xFFEB7A, 0xFFE34D, 0xC9AE1F, 0x6F5F0C, 0x4A3F06,
    ];

    #[test]
    fn the_dark_theme_uses_the_lighter_shade_of_windows() {
        assert_eq!(accent(true, 0x0F3D20, GREEN), rgb(0x8CCBA0));
        assert_eq!(accent(true, 0x0078D4, BLUE), rgb(0x4CC2FF));
        assert_eq!(accent(true, 0xFFE34D, YELLOW), rgb(0xFFF2A8));
    }

    #[test]
    fn the_dark_theme_uses_the_lightest_shade_if_the_usual_one_is_too_dark() {
        let mut s = GREEN;
        s[1] = 0x3F7D55;
        assert_eq!(accent(true, 0x0F3D20, s), rgb(0xB5E3C4));
        // Nothing reaches the contrast: the best there is.
        s[0] = 0x4F8D65;
        assert_eq!(accent(true, 0x0F3D20, s), rgb(0x4F8D65));
    }

    #[test]
    fn the_light_theme_keeps_a_dark_accent_color() {
        assert_eq!(accent(false, 0x0F3D20, GREEN), rgb(0x0F3D20));
    }

    #[test]
    fn the_light_theme_uses_a_darker_shade_of_a_light_accent_color() {
        assert_eq!(accent(false, 0x0078D4, BLUE), rgb(0x0067C0));
        // The first darker shade is still too light.
        assert_eq!(accent(false, 0xFFE34D, YELLOW), rgb(0x6F5F0C));
    }

    #[test]
    fn both_themes_follow_the_accent_color_of_apps() {
        // The frames of windows can have another color, here a dark red.
        assert_eq!(accent(true, 0x401010, BLUE), rgb(0x4CC2FF));
        assert_eq!(accent(false, 0x401010, BLUE), rgb(0x0067C0));
        assert_eq!(accent(false, 0x401010, GREEN), rgb(0x0F3D20));
    }

    #[test]
    fn the_accent_color_stands_out_from_the_rest_of_the_bar() {
        for (chosen, of_windows) in [(0x0F3D20, GREEN), (0x0078D4, BLUE), (0xFFE34D, YELLOW)] {
            for dark in [true, false] {
                let c = accent(dark, chosen, of_windows);
                let p = palette(dark, c);
                let bar = over(p.bar_track, taskbar(dark));
                assert!(contrast(c, bar) >= 3.0, "{chosen:06X}, dark: {dark}");
                assert!(
                    contrast(c, taskbar(dark)) >= 3.0,
                    "{chosen:06X}, dark: {dark}"
                );
            }
        }
    }

    #[test]
    fn contrast_follows_wcag() {
        let (black, white) = (rgb(0), rgb(0xFFFFFF));
        assert!((contrast(black, white) - 21.0).abs() < 0.01);
        assert!((contrast(white, black) - 21.0).abs() < 0.01);
        assert!((contrast(rgb(0x777777), white) - 4.48).abs() < 0.01);
    }

    #[test]
    fn without_shades_the_accent_color_stays_as_it_is() {
        for dark in [true, false] {
            for chosen in [0x0F3D20, 0x0078D4, 0xFFE34D] {
                assert_eq!(accent_for(dark, rgb(chosen), None), rgb(chosen));
            }
        }
        assert_eq!(shades(false, None), None);
        assert_eq!(shades(false, Some(&[])), None);
        assert_eq!(shades(false, Some(&stored(BLUE)[..27])), None);
        assert_eq!(shades(false, Some(&[0; 32])), None);
    }

    #[test]
    fn a_high_contrast_theme_keeps_the_accent_color() {
        let value = stored(BLUE);
        assert!(shades(false, Some(&value)).is_some());
        assert_eq!(shades(true, Some(&value)), None);
    }

    #[test]
    fn text_and_icons_get_the_same_accent_color_as_bars() {
        let p = palette(true, accent(true, 0x0F3D20, GREEN));
        assert_eq!(resolve(&Color::Accent, &p), p.accent);
        // A color of the widget itself stays, also if it is the accent color.
        let own = Color::Rgb(0x0F, 0x3D, 0x20);
        assert_eq!(resolve(&own, &p), rgb(0x0F3D20));
    }
}
