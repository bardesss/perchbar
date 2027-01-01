//! Display model: the JSON a widget returns, parsed and validated.

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

const MIN_ROTATE_SECS: u32 = 2;
const MAX_TEXT_CHARS: usize = 120;
const MAX_SPARK_POINTS: usize = 60;
const MIN_SPARK_POINTS: usize = 2;
/// Narrower there is no room for a line.
const MIN_SPARK_WIDTH_DIP: u32 = 8;
const MAX_FRAMES: usize = 16;
const MAX_BLOCKS_PER_FRAME: usize = 8;
const MAX_TOOLTIP_CHARS: usize = 500;
const MAX_ICON_REF_CHARS: usize = 128;
const MAX_BAR_WIDTH_DIP: u32 = 200;
const MIN_TEXT_WIDTH_DIP: u32 = 20;
const MAX_TEXT_WIDTH_DIP: u32 = 300;
const MAX_KEY_CHARS: usize = 300;
const MAX_ACTION_CHARS: usize = 64;
const MAX_LABEL_CHARS: usize = 120;
const MAX_HIDE_CHARS: usize = 120;

/// Cuts `s` to at most `max` characters, the last one an ellipsis.
pub(crate) fn truncate_chars(s: &mut String, max: usize) {
    if s.chars().count() > max {
        let mut cut: String = s.chars().take(max.saturating_sub(1)).collect();
        cut.push('…');
        *s = cut;
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DisplayError {
    #[error("invalid display output: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Color {
    #[default]
    Default,
    Muted,
    Up,
    Down,
    Warn,
    Accent,
    Rgb(u8, u8, u8),
}

impl Color {
    fn parse(s: &str) -> Result<Color, String> {
        match s {
            "default" => Ok(Color::Default),
            "muted" => Ok(Color::Muted),
            "up" => Ok(Color::Up),
            "down" => Ok(Color::Down),
            "warn" => Ok(Color::Warn),
            "accent" => Ok(Color::Accent),
            _ => {
                let hex = s
                    .strip_prefix('#')
                    .filter(|h| h.len() == 6 && h.bytes().all(|b| b.is_ascii_hexdigit()))
                    .ok_or_else(|| format!("invalid color {s:?}"))?;
                let v = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).unwrap();
                Ok(Color::Rgb(v(0), v(2), v(4)))
            }
        }
    }
}

impl<'de> Deserialize<'de> for Color {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Color::parse(&s).map_err(D::Error::custom)
    }
}

impl Serialize for Color {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let text = match self {
            Color::Default => "default".to_string(),
            Color::Muted => "muted".to_string(),
            Color::Up => "up".to_string(),
            Color::Down => "down".to_string(),
            Color::Warn => "warn".to_string(),
            Color::Accent => "accent".to_string(),
            Color::Rgb(r, g, b) => format!("#{r:02X}{g:02X}{b:02X}"),
        };
        s.serialize_str(&text)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TextSize {
    #[default]
    Normal,
    Small,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum Block {
    Text {
        value: String,
        #[serde(default)]
        color: Color,
        #[serde(default)]
        size: TextSize,
        /// A fixed width in DIPs, whatever the text.
        #[serde(default)]
        width: Option<u32>,
        /// Text that does not fit in `width` slides to its end once.
        #[serde(default)]
        scroll: bool,
        /// A click on the block runs the widget with this name.
        #[serde(default)]
        action: Option<String>,
        /// What the button does, shown as its tooltip.
        #[serde(default)]
        label: Option<String>,
        /// A button that cannot be used now.
        #[serde(default)]
        disabled: bool,
    },
    Icon {
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        src: Option<String>,
        #[serde(default)]
        tint: bool,
        #[serde(default)]
        color: Color,
        #[serde(default)]
        action: Option<String>,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        disabled: bool,
    },
    Bar {
        value: f64,
        #[serde(default)]
        color: Color,
        #[serde(default)]
        width: Option<u32>,
        /// How much `value` grows each second, counted from the run.
        #[serde(default, rename = "perSecond")]
        per_second: f64,
    },
    /// A cover, by the id Perchbar gave it; without one the `music` icon.
    Image {
        #[serde(default)]
        src: Option<String>,
        #[serde(default)]
        action: Option<String>,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        disabled: bool,
    },
    Ring {
        value: f64,
        #[serde(default)]
        color: Color,
    },
    Spark {
        values: Vec<f64>,
        #[serde(default)]
        color: Color,
        #[serde(default)]
        width: Option<u32>,
        /// The values at the bottom and the top. Without them these are the
        /// lowest and the highest of `values`.
        #[serde(default)]
        min: Option<f64>,
        #[serde(default)]
        max: Option<f64>,
        /// How many values fill the width. Fewer start further to the right.
        #[serde(default)]
        points: Option<usize>,
    },
    Stack {
        top: Box<Block>,
        bottom: Box<Block>,
    },
}

/// A block that can be clicked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Button<'a> {
    pub action: &'a str,
    pub label: &'a str,
    pub disabled: bool,
}

impl Block {
    pub fn button(&self) -> Option<Button<'_>> {
        let (Block::Text {
            action,
            label,
            disabled,
            ..
        }
        | Block::Icon {
            action,
            label,
            disabled,
            ..
        }
        | Block::Image {
            action,
            label,
            disabled,
            ..
        }) = self
        else {
            return None;
        };
        Some(Button {
            action: action.as_deref()?,
            label: label.as_deref().unwrap_or_default(),
            disabled: *disabled,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Frame {
    pub blocks: Vec<Block>,
    #[serde(default)]
    pub tooltip: Option<String>,
    /// Only in the single-frame shorthand; `parse` moves it to the output.
    #[serde(default)]
    pub key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Output {
    pub frames: Vec<Frame>,
    #[serde(default)]
    pub rotate: Option<u32>,
    /// When it differs from the previous run, the first frame shows again.
    #[serde(default)]
    pub key: Option<String>,
    /// Why the widget takes itself off the taskbar for now. There are no
    /// frames then.
    #[serde(default)]
    pub hide: Option<String>,
}

impl Output {
    /// Whether any bar moves by itself.
    pub fn has_moving_bar(&self) -> bool {
        fn moves(b: &Block) -> bool {
            match b {
                Block::Bar { per_second, .. } => *per_second != 0.0,
                Block::Stack { top, bottom } => moves(top) || moves(bottom),
                _ => false,
            }
        }
        self.frames.iter().flat_map(|f| &f.blocks).any(moves)
    }

    /// The ids in its `image` blocks. A stack cannot hold one.
    pub fn covers(&self) -> Vec<&str> {
        let blocks = self.frames.iter().flat_map(|f| &f.blocks);
        blocks
            .filter_map(|b| match b {
                Block::Image { src, .. } => src.as_deref(),
                _ => None,
            })
            .collect()
    }

    /// Leaves only the `music` icon in its `image` blocks.
    pub fn forget_covers(&mut self) {
        for block in self.frames.iter_mut().flat_map(|f| &mut f.blocks) {
            if let Block::Image { src, .. } = block {
                *src = None;
            }
        }
    }
}

/// What a widget returns to leave the taskbar for now: only why.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hide {
    hide: String,
}

fn parse_hide(v: serde_json::Value) -> Result<Output, DisplayError> {
    let Hide { mut hide } = serde_json::from_value(v)
        .map_err(|e| DisplayError::Invalid(format!("hide takes a text and nothing else: {e}")))?;
    if hide.trim().is_empty() {
        return Err(DisplayError::Invalid("hide needs a reason".into()));
    }
    truncate_chars(&mut hide, MAX_HIDE_CHARS);
    Ok(Output {
        frames: Vec::new(),
        rotate: None,
        key: None,
        hide: Some(hide),
    })
}

/// Parse and validate a widget's returned value. Accepts a full `Output`
/// (has `frames`), a single `Frame` (shorthand) or a `Hide`.
pub fn parse(mut v: serde_json::Value) -> Result<Output, DisplayError> {
    let invalid = |e: serde_json::Error| DisplayError::Invalid(e.to_string());
    let has = |key: &str| v.as_object().is_some_and(|o| o.contains_key(key));
    if has("hide") {
        return parse_hide(v);
    }
    let is_output = has("frames");
    let mut out = if is_output {
        // Perchbar 0.4.0 and older accepted `click` here and did nothing with
        // it. It is ignored, so those widgets keep working.
        if let Some(o) = v.as_object_mut() {
            o.remove("click");
        }
        serde_json::from_value::<Output>(v).map_err(invalid)?
    } else {
        let mut frame = serde_json::from_value::<Frame>(v).map_err(invalid)?;
        let key = frame.key.take();
        Output {
            frames: vec![frame],
            rotate: None,
            key,
            hide: None,
        }
    };
    validate(&mut out)?;
    Ok(out)
}

fn validate(out: &mut Output) -> Result<(), DisplayError> {
    if out.frames.is_empty() {
        return Err(DisplayError::Invalid("frames must not be empty".into()));
    }
    if out.frames.len() > MAX_FRAMES {
        return Err(DisplayError::Invalid(format!(
            "at most {MAX_FRAMES} frames allowed, got {}",
            out.frames.len()
        )));
    }
    if let Some(r) = out.rotate.as_mut() {
        *r = (*r).max(MIN_ROTATE_SECS);
    }
    if let Some(k) = out.key.as_mut() {
        truncate_chars(k, MAX_KEY_CHARS);
    }
    for frame in &mut out.frames {
        if frame.key.is_some() {
            return Err(DisplayError::Invalid(
                "key goes next to frames, not in a frame".into(),
            ));
        }
        if frame.blocks.len() > MAX_BLOCKS_PER_FRAME {
            return Err(DisplayError::Invalid(format!(
                "at most {MAX_BLOCKS_PER_FRAME} blocks per frame allowed, got {}",
                frame.blocks.len()
            )));
        }
        if let Some(t) = frame.tooltip.as_mut() {
            truncate_chars(t, MAX_TOOLTIP_CHARS);
        }
        for block in &mut frame.blocks {
            validate_block(block, false)?;
        }
    }
    Ok(())
}

fn clamp_unit(v: f64, what: &str) -> Result<f64, DisplayError> {
    if v.is_finite() {
        Ok(v.clamp(0.0, 1.0))
    } else {
        Err(DisplayError::Invalid(format!(
            "{what} value must be a number"
        )))
    }
}

/// Checks the fields that make a block a button, and cuts a long label.
fn validate_button(
    action: Option<&str>,
    label: Option<&mut String>,
    disabled: bool,
    in_stack: bool,
) -> Result<(), DisplayError> {
    let invalid = |why: &str| Err(DisplayError::Invalid(why.into()));
    let Some(action) = action else {
        return match label {
            Some(_) => invalid("label needs an action"),
            None if disabled => invalid("disabled needs an action"),
            None => Ok(()),
        };
    };
    if in_stack {
        return invalid("a button cannot be in a stack");
    }
    if !(1..=MAX_ACTION_CHARS).contains(&action.chars().count()) {
        return Err(DisplayError::Invalid(format!(
            "action must be 1 to {MAX_ACTION_CHARS} characters"
        )));
    }
    match label {
        Some(l) if !l.trim().is_empty() => {
            truncate_chars(l, MAX_LABEL_CHARS);
            Ok(())
        }
        _ => invalid("action needs a label"),
    }
}

fn validate_block(block: &mut Block, in_stack: bool) -> Result<(), DisplayError> {
    if let Block::Text {
        action,
        label,
        disabled,
        ..
    }
    | Block::Icon {
        action,
        label,
        disabled,
        ..
    }
    | Block::Image {
        action,
        label,
        disabled,
        ..
    } = block
    {
        validate_button(action.as_deref(), label.as_mut(), *disabled, in_stack)?;
    }
    match block {
        Block::Text {
            value,
            width,
            scroll,
            ..
        } => {
            if *scroll && width.is_none() {
                return Err(DisplayError::Invalid("scroll needs a width".into()));
            }
            if let Some(w) = width.as_mut() {
                *w = (*w).clamp(MIN_TEXT_WIDTH_DIP, MAX_TEXT_WIDTH_DIP);
            }
            if value.chars().count() > MAX_TEXT_CHARS {
                let mut s: String = value.chars().take(MAX_TEXT_CHARS).collect();
                s.push('…');
                *value = s;
            }
        }
        Block::Icon { name, src, .. } => match (name.as_deref(), src.as_deref()) {
            (Some(r), _) | (_, Some(r)) if r.chars().count() > MAX_ICON_REF_CHARS => {
                return Err(DisplayError::Invalid(format!(
                    "icon name or src must be at most {MAX_ICON_REF_CHARS} characters"
                )))
            }
            (Some(_), Some(_)) => {
                return Err(DisplayError::Invalid(
                    "icon takes either name or src, not both".into(),
                ))
            }
            (None, None) => return Err(DisplayError::Invalid("icon needs a name or a src".into())),
            (Some(n), None) if n.trim().is_empty() => {
                return Err(DisplayError::Invalid("icon name must not be empty".into()))
            }
            (None, Some(s)) => check_icon_src(s)?,
            _ => {}
        },
        Block::Bar {
            value,
            width,
            per_second,
            ..
        } => {
            *value = clamp_unit(*value, "bar")?;
            if !per_second.is_finite() {
                return Err(DisplayError::Invalid(
                    "bar perSecond must be a number".into(),
                ));
            }
            *per_second = per_second.clamp(-1.0, 1.0);
            if let Some(w) = width.as_mut() {
                *w = (*w).min(MAX_BAR_WIDTH_DIP);
            }
        }
        Block::Image { .. } if in_stack => {
            return Err(DisplayError::Invalid("image cannot be in a stack".into()))
        }
        Block::Image { src, .. } => {
            if src
                .as_ref()
                .is_some_and(|s| s.chars().count() > MAX_ICON_REF_CHARS)
            {
                return Err(DisplayError::Invalid(format!(
                    "image src must be at most {MAX_ICON_REF_CHARS} characters"
                )));
            }
        }
        Block::Ring { value, .. } => *value = clamp_unit(*value, "ring")?,
        Block::Spark {
            values,
            width,
            min,
            max,
            points,
            ..
        } => {
            if values.iter().any(|v| !v.is_finite()) {
                return Err(DisplayError::Invalid("spark values must be numbers".into()));
            }
            if values.len() < MIN_SPARK_POINTS {
                return Err(DisplayError::Invalid(
                    "spark needs at least 2 points".into(),
                ));
            }
            if [*min, *max].iter().flatten().any(|v| !v.is_finite())
                || min.zip(*max).is_some_and(|(min, max)| min >= max)
            {
                return Err(DisplayError::Invalid(
                    "spark min must be a number below max".into(),
                ));
            }
            if let Some(w) = width.as_mut() {
                *w = (*w).clamp(MIN_SPARK_WIDTH_DIP, MAX_BAR_WIDTH_DIP);
            }
            if let Some(p) = points.as_mut() {
                *p = (*p).clamp(MIN_SPARK_POINTS, MAX_SPARK_POINTS);
            }
            let excess = values
                .len()
                .saturating_sub(points.unwrap_or(MAX_SPARK_POINTS));
            values.drain(..excess);
        }
        Block::Stack { top, bottom } => {
            if in_stack
                || matches!(**top, Block::Stack { .. })
                || matches!(**bottom, Block::Stack { .. })
            {
                return Err(DisplayError::Invalid("stacks cannot be nested".into()));
            }
            validate_block(top, true)?;
            validate_block(bottom, true)?;
        }
    }
    Ok(())
}

/// Syntactic check only; the file's existence is checked at render time.
fn check_icon_src(src: &str) -> Result<(), DisplayError> {
    let bad = |why: &str| Err(DisplayError::Invalid(format!("icon src {src:?}: {why}")));
    if src.is_empty() {
        return bad("empty");
    }
    if src.contains("://") {
        return bad("must not contain a scheme");
    }
    if src.starts_with('/') || src.starts_with('\\') {
        return bad("must be relative");
    }
    let b = src.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return bad("must not have a drive letter");
    }
    if src.split(['/', '\\']).any(|seg| seg == "..") {
        return bad("must not contain '..'");
    }
    let lower = src.to_ascii_lowercase();
    if !(lower.ends_with(".svg") || lower.ends_with(".png")) {
        return bad("must be .svg or .png");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn text_frame() -> serde_json::Value {
        json!({"blocks":[{"type":"text","value":"x"}]})
    }

    fn one_block(b: serde_json::Value) -> Result<Output, DisplayError> {
        parse(json!({ "blocks": [b] }))
    }

    #[test]
    fn single_frame_shorthand() {
        let o = parse(json!({"blocks":[{"type":"text","value":"BTC $1"}]})).unwrap();
        assert_eq!(o.frames.len(), 1);
        match &o.frames[0].blocks[0] {
            Block::Text {
                value, color, size, ..
            } => {
                assert_eq!(value, "BTC $1");
                assert_eq!(*color, Color::Default);
                assert_eq!(*size, TextSize::Normal);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn a_widget_can_hide_itself() {
        let o = parse(json!({"hide": "Nothing is playing"})).unwrap();
        assert_eq!(o.hide.as_deref(), Some("Nothing is playing"));
        assert!(o.frames.is_empty());
        assert_eq!(parse(text_frame()).unwrap().hide, None);
        let long = parse(json!({"hide": "x".repeat(121)})).unwrap();
        let long = long.hide.unwrap();
        assert_eq!(long.chars().count(), 120);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn hiding_needs_a_reason_and_nothing_else() {
        for hide in [json!(""), json!("  "), json!(true), json!(null)] {
            assert!(parse(json!({ "hide": hide })).is_err(), "{hide}");
        }
        for (key, value) in [
            ("blocks", json!([])),
            ("frames", json!([text_frame()])),
            ("tooltip", json!("x")),
            ("key", json!("x")),
        ] {
            assert!(parse(json!({"hide": "x", key: value})).is_err(), "{key}");
        }
        // Nothing at all is still a mistake, not a wish to hide.
        assert!(parse(json!(null)).is_err());
        assert!(parse(json!({})).is_err());
    }

    #[test]
    fn full_output_with_rotate() {
        let o = parse(json!({"frames":[text_frame(), text_frame()],"rotate":5})).unwrap();
        assert_eq!(o.frames.len(), 2);
        assert_eq!(o.rotate, Some(5));
    }

    #[test]
    fn old_click_is_ignored() {
        let with = parse(json!({"frames":[text_frame()],"click":"settings"})).unwrap();
        assert_eq!(with, parse(json!({"frames":[text_frame()]})).unwrap());
        // Any other unknown field is still an error.
        assert!(parse(json!({"frames":[text_frame()],"clik":"settings"})).is_err());
    }

    #[test]
    fn spark_can_have_a_fixed_scale_and_width() {
        let spark = |more: serde_json::Value| {
            let mut b = json!({"type":"spark","values":[1, 2, 3]});
            b.as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            one_block(b).map(|o| o.frames[0].blocks[0].clone())
        };
        let Ok(Block::Spark {
            values,
            width,
            min,
            max,
            points,
            ..
        }) = spark(json!({"min":0,"max":1,"width":500,"points":500}))
        else {
            panic!("not a spark");
        };
        assert_eq!(values, [1.0, 2.0, 3.0]);
        assert_eq!((min, max), (Some(0.0), Some(1.0)));
        assert_eq!((width, points), (Some(200), Some(60)));
        // Only the last ones fit.
        let last = spark(json!({"points":2,"width":1})).unwrap();
        assert!(
            matches!(&last, Block::Spark { values, width: Some(8), .. } if *values == [2.0, 3.0]),
            "{last:?}"
        );
        assert!(spark(json!({"min":1,"max":1})).is_err());
        assert!(spark(json!({"min":5})).is_ok());
    }

    #[test]
    fn rotate_below_two_is_raised() {
        let o = parse(json!({"frames":[text_frame()],"rotate":1})).unwrap();
        assert_eq!(o.rotate, Some(2));
    }

    #[test]
    fn bar_value_is_clamped() {
        let hi = one_block(json!({"type":"bar","value":1.7})).unwrap();
        assert!(matches!(hi.frames[0].blocks[0], Block::Bar { value, .. } if value == 1.0));
        let lo = one_block(json!({"type":"bar","value":-0.2})).unwrap();
        assert!(matches!(lo.frames[0].blocks[0], Block::Bar { value, .. } if value == 0.0));
        // json! turns NaN into null, which f64 rejects.
        assert!(one_block(json!({"type":"bar","value":f64::NAN})).is_err());
        // A real NaN that bypasses serde is still rejected by validation.
        let mut o = Output {
            frames: vec![Frame {
                blocks: vec![Block::Ring {
                    value: f64::NAN,
                    color: Color::Default,
                }],
                tooltip: None,
                key: None,
            }],
            rotate: None,
            key: None,
            hide: None,
        };
        assert!(validate(&mut o).is_err());
    }

    #[test]
    fn hex_color_parses() {
        let o = one_block(json!({"type":"text","value":"a","color":"#1A2b3C"})).unwrap();
        assert!(matches!(
            o.frames[0].blocks[0],
            Block::Text {
                color: Color::Rgb(0x1A, 0x2B, 0x3C),
                ..
            }
        ));
        assert!(one_block(json!({"type":"text","value":"a","color":"#12345"})).is_err());
        assert!(one_block(json!({"type":"text","value":"a","color":"red"})).is_err());
        assert!(one_block(json!({"type":"text","value":"a","color":"up"})).is_ok());
    }

    #[test]
    fn nested_stack_rejected() {
        let t = json!({"type":"text","value":"a"});
        let ok = one_block(json!({"type":"stack","top":t,"bottom":t}));
        assert!(ok.is_ok());
        let inner = json!({"type":"stack","top":t,"bottom":t});
        assert!(one_block(json!({"type":"stack","top":inner,"bottom":t})).is_err());
        assert!(one_block(json!({"type":"stack","top":t,"bottom":inner})).is_err());
    }

    #[test]
    fn empty_frames_rejected() {
        assert!(parse(json!({"frames":[]})).is_err());
    }

    #[test]
    fn text_is_capped() {
        let long = "é".repeat(500);
        let o = one_block(json!({"type":"text","value":long})).unwrap();
        match &o.frames[0].blocks[0] {
            Block::Text { value, .. } => {
                assert_eq!(value.chars().count(), 121);
                assert!(value.ends_with('…'));
                assert!(value.starts_with("éé"));
            }
            other => panic!("unexpected {other:?}"),
        }
        let exact = "a".repeat(120);
        let o = one_block(json!({"type":"text","value":exact})).unwrap();
        assert!(matches!(&o.frames[0].blocks[0],
            Block::Text { value, .. } if value.chars().count() == 120 && !value.ends_with('…')));
    }

    #[test]
    fn spark_needs_two_points() {
        assert!(one_block(json!({"type":"spark","values":[1]})).is_err());
        let vals: Vec<f64> = (0..100).map(f64::from).collect();
        let o = one_block(json!({"type":"spark","values":vals})).unwrap();
        match &o.frames[0].blocks[0] {
            Block::Spark { values, .. } => {
                assert_eq!(values.len(), 60);
                assert_eq!(values[0], 40.0);
                assert_eq!(values[59], 99.0);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn icon_needs_exactly_one_of_name_or_src() {
        assert!(one_block(json!({"type":"icon","name":"sun","src":"a.svg"})).is_err());
        assert!(one_block(json!({"type":"icon"})).is_err());
        assert!(one_block(json!({"type":"icon","name":"sun"})).is_ok());
        assert!(one_block(json!({"type":"icon","src":"a.svg","tint":true})).is_ok());
    }

    #[test]
    fn more_than_16_frames_rejected() {
        let ok: Vec<_> = (0..16).map(|_| text_frame()).collect();
        assert_eq!(parse(json!({ "frames": ok })).unwrap().frames.len(), 16);
        let too_many: Vec<_> = (0..17).map(|_| text_frame()).collect();
        let err = parse(json!({ "frames": too_many }))
            .unwrap_err()
            .to_string();
        assert!(err.contains("at most 16 frames"), "{err}");
    }

    #[test]
    fn more_than_8_blocks_per_frame_rejected() {
        let t = json!({"type":"text","value":"a"});
        let eight: Vec<_> = (0..8).map(|_| t.clone()).collect();
        assert_eq!(
            parse(json!({ "blocks": eight })).unwrap().frames[0]
                .blocks
                .len(),
            8
        );
        let nine: Vec<_> = (0..9).map(|_| t.clone()).collect();
        let err = parse(json!({ "blocks": nine })).unwrap_err().to_string();
        assert!(err.contains("at most 8 blocks"), "{err}");
    }

    #[test]
    fn tooltip_is_truncated_to_500_chars() {
        let long = "é".repeat(2000);
        let o = parse(json!({"blocks":[], "tooltip": long})).unwrap();
        let t = o.frames[0].tooltip.as_deref().unwrap();
        assert_eq!(t.chars().count(), 500);
        assert!(t.ends_with('…'));
        let exact = "a".repeat(500);
        let o = parse(json!({"blocks":[], "tooltip": exact})).unwrap();
        assert_eq!(o.frames[0].tooltip.as_deref(), Some(exact.as_str()));
    }

    #[test]
    fn icon_name_and_src_longer_than_128_chars_rejected() {
        let name = "a".repeat(128);
        assert!(one_block(json!({"type":"icon","name":name})).is_ok());
        let name = "a".repeat(129);
        let err = one_block(json!({"type":"icon","name":name}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("at most 128"), "{err}");
        let src = format!("{}.svg", "a".repeat(124));
        assert!(one_block(json!({"type":"icon","src":src})).is_ok());
        let src = format!("{}.svg", "a".repeat(125));
        let err = one_block(json!({"type":"icon","src":src}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("at most 128"), "{err}");
    }

    #[test]
    fn bar_width_is_clamped_to_200() {
        let o = one_block(json!({"type":"bar","value":0.5,"width":100000})).unwrap();
        assert!(matches!(
            o.frames[0].blocks[0],
            Block::Bar {
                width: Some(200),
                ..
            }
        ));
        let o = one_block(json!({"type":"bar","value":0.5,"width":40})).unwrap();
        assert!(matches!(
            o.frames[0].blocks[0],
            Block::Bar {
                width: Some(40),
                ..
            }
        ));
    }

    #[test]
    fn text_width_is_kept_between_20_and_300() {
        for (given, want) in [(5, 20), (90, 90), (1000, 300)] {
            let o = one_block(json!({"type":"text","value":"a","width":given})).unwrap();
            assert!(
                matches!(o.frames[0].blocks[0], Block::Text { width: Some(w), .. } if w == want),
                "{given}"
            );
        }
    }

    #[test]
    fn scroll_needs_a_width() {
        let err = one_block(json!({"type":"text","value":"a","scroll":true}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("scroll needs a width"), "{err}");
        let ok = one_block(json!({"type":"text","value":"a","scroll":true,"width":90})).unwrap();
        assert!(matches!(
            ok.frames[0].blocks[0],
            Block::Text { scroll: true, .. }
        ));
        assert!(one_block(json!({"type":"text","value":"a","scroll":false})).is_ok());
    }

    #[test]
    fn per_second_is_a_number_between_minus_1_and_1() {
        for (given, want) in [(5.0, 1.0), (-5.0, -1.0), (0.004, 0.004)] {
            let o = one_block(json!({"type":"bar","value":0.5,"perSecond":given})).unwrap();
            assert!(
                matches!(o.frames[0].blocks[0], Block::Bar { per_second, .. } if per_second == want),
                "{given}"
            );
        }
        let mut o = one_block(json!({"type":"bar","value":0.5})).unwrap();
        assert!(!o.has_moving_bar());
        if let Block::Bar { per_second, .. } = &mut o.frames[0].blocks[0] {
            *per_second = f64::INFINITY;
        }
        assert!(validate(&mut o).is_err());
    }

    #[test]
    fn a_moving_bar_is_found_in_a_stack_and_in_any_frame() {
        let t = json!({"type":"text","value":"a"});
        let bar = json!({"type":"bar","value":0.5,"perSecond":-0.1});
        let o = parse(json!({"frames":[
            {"blocks":[t]},
            {"blocks":[{"type":"stack","top":t,"bottom":bar}]}
        ]}))
        .unwrap();
        assert!(o.has_moving_bar());
        assert!(!one_block(t).unwrap().has_moving_bar());
    }

    #[test]
    fn image_takes_text_or_null() {
        for (b, want) in [
            (json!({"type":"image","src":null}), None),
            (json!({"type":"image"}), None),
            (json!({"type":"image","src":"abc"}), Some("abc")),
        ] {
            let o = one_block(b).unwrap();
            assert!(
                matches!(&o.frames[0].blocks[0], Block::Image { src, .. } if src.as_deref() == want)
            );
        }
        assert!(one_block(json!({"type":"image","src":"a".repeat(128)})).is_ok());
        assert!(one_block(json!({"type":"image","src":"a".repeat(129)})).is_err());
        let t = json!({"type":"text","value":"a"});
        let image = json!({"type":"image"});
        for stack in [
            json!({"type":"stack","top":image,"bottom":t}),
            json!({"type":"stack","top":t,"bottom":image}),
        ] {
            let err = one_block(stack).unwrap_err().to_string();
            assert!(err.contains("image cannot be in a stack"), "{err}");
        }
    }

    #[test]
    fn key_works_with_and_without_frames() {
        let blocks = json!([{"type":"text","value":"x"}]);
        let short = parse(json!({"blocks":blocks,"key":"a"})).unwrap();
        assert_eq!(short.key.as_deref(), Some("a"));
        let full = parse(json!({"frames":[{"blocks":blocks}],"key":"a"})).unwrap();
        assert_eq!(full, short);
        let err = parse(json!({"frames":[{"blocks":blocks,"key":"a"}]}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("key"), "{err}");
        let long = parse(json!({"blocks":blocks,"key":"a".repeat(301)})).unwrap();
        let key = long.key.unwrap();
        assert_eq!(key.chars().count(), 300);
        assert!(key.ends_with('…'));
    }

    fn error_of(b: serde_json::Value) -> String {
        one_block(b).unwrap_err().to_string()
    }

    #[test]
    fn text_icon_and_image_can_be_buttons() {
        for mut b in [
            json!({"type":"text","value":"Skip"}),
            json!({"type":"icon","name":"next"}),
            json!({"type":"image"}),
        ] {
            b["action"] = json!("next");
            b["label"] = json!("Next song");
            for disabled in [false, true] {
                if disabled {
                    b["disabled"] = json!(true);
                }
                let o = one_block(b.clone()).unwrap();
                let want = Button {
                    action: "next",
                    label: "Next song",
                    disabled,
                };
                assert_eq!(o.frames[0].blocks[0].button(), Some(want), "{b}");
            }
        }
    }

    #[test]
    fn a_block_without_an_action_is_no_button() {
        for b in [
            json!({"type":"text","value":"a"}),
            json!({"type":"icon","name":"next"}),
            json!({"type":"image"}),
            json!({"type":"ring","value":0.5}),
        ] {
            assert_eq!(one_block(b).unwrap().frames[0].blocks[0].button(), None);
        }
    }

    #[test]
    fn an_action_needs_a_label() {
        for b in [
            json!({"type":"icon","name":"next","action":"next"}),
            json!({"type":"icon","name":"next","action":"next","label":" "}),
        ] {
            let err = error_of(b);
            assert!(err.contains("action needs a label"), "{err}");
        }
    }

    #[test]
    fn a_label_needs_an_action() {
        for b in [
            json!({"type":"icon","name":"next","label":"Next song"}),
            json!({"type":"icon","name":"next","disabled":true}),
        ] {
            let err = error_of(b);
            assert!(err.contains("needs an action"), "{err}");
        }
    }

    #[test]
    fn an_action_is_1_to_64_characters() {
        let button = |a: &str| json!({"type":"text","value":"a","action":a,"label":"b"});
        assert!(one_block(button("")).is_err());
        assert!(one_block(button(&"é".repeat(64))).is_ok());
        assert!(one_block(button(&"a".repeat(65))).is_err());
    }

    #[test]
    fn a_long_label_is_cut() {
        let long = "é".repeat(200);
        let o = one_block(json!({"type":"text","value":"a","action":"a","label":long})).unwrap();
        let label = o.frames[0].blocks[0].button().unwrap().label;
        assert_eq!(label.chars().count(), 120);
        assert!(label.ends_with('…'));
    }

    #[test]
    fn a_button_cannot_be_in_a_stack() {
        let t = json!({"type":"text","value":"a"});
        let button = json!({"type":"text","value":"a","action":"a","label":"b"});
        for stack in [
            json!({"type":"stack","top":button,"bottom":t}),
            json!({"type":"stack","top":t,"bottom":button}),
        ] {
            let err = error_of(stack);
            assert!(err.contains("button cannot be in a stack"), "{err}");
        }
    }

    #[test]
    fn a_bar_cannot_be_a_button() {
        assert!(one_block(json!({"type":"bar","value":0.5,"action":"a","label":"b"})).is_err());
    }

    #[test]
    fn stacked_bar_width_is_clamped_too() {
        let bar = json!({"type":"bar","value":0.5,"width":5000});
        let t = json!({"type":"text","value":"a"});
        let o = one_block(json!({"type":"stack","top":bar,"bottom":t})).unwrap();
        match &o.frames[0].blocks[0] {
            Block::Stack { top, .. } => {
                assert!(matches!(
                    **top,
                    Block::Bar {
                        width: Some(200),
                        ..
                    }
                ))
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn icon_src_must_be_relative_svg_or_png() {
        for ok in ["logo.svg", "img/logo.png", "img\\LOGO.PNG"] {
            assert!(one_block(json!({"type":"icon","src":ok})).is_ok(), "{ok}");
        }
        for bad in [
            "../x.svg",
            "a/../x.svg",
            "a\\..\\x.svg",
            "C:\\x.png",
            "c:x.png",
            "/x.png",
            "\\x.png",
            "https://x/y.png",
            "logo.gif",
            "",
        ] {
            assert!(
                one_block(json!({"type":"icon","src":bad})).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn an_output_can_forget_its_covers() {
        let mut o = parse(json!({ "frames": [
            { "blocks": [
                { "type": "image", "src": "a", "action": "go", "label": "Go" },
                { "type": "text", "value": "x" }
            ] },
            { "blocks": [{ "type": "image" }, { "type": "image", "src": "b" }] }
        ] }))
        .unwrap();
        assert_eq!(o.covers(), ["a", "b"]);
        o.forget_covers();
        assert_eq!(o.covers(), [] as [&str; 0]);
        let button = &o.frames[0].blocks[0];
        assert!(matches!(button, Block::Image { action: Some(a), .. } if a == "go"));
    }
}
