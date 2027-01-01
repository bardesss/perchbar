//! Pure strip layout: where each slot goes, how wide it is, which frame or
//! group member is showing, which slots overflow into "+N", and where the
//! "+N" flyout and its rows go.
//! No Win32 calls here; text measurement is injected through [`Measure`].
//!
//! Positions and widths of slots run along the taskbar. On a vertical one, a
//! "column", that is from top to bottom: `x_dip` is a slot's top and
//! `width_dip` its height.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::RECT;

use crate::display::{Block, Frame, Output, TextSize};
use crate::strip::model::{Slot, SlotKind, SlotState, StripModel};

pub const SLOT_GAP_DIP: f32 = 12.0;
pub const SLOT_PAD_DIP: f32 = 4.0;
pub const BLOCK_GAP_DIP: f32 = 4.0;
/// Space between two lines of a slot in a column.
pub const LINE_GAP_DIP: f32 = 2.0;
/// Space left and right of a slot's lines in a column.
pub const COLUMN_PAD_DIP: f32 = 2.0;
/// How many lines one text may take in a column.
const MAX_TEXT_LINES: usize = 3;
/// Room under a slot's lines in a column for the rotation dots.
pub const COLUMN_DOTS_DIP: f32 = 6.0;
/// Height of "+N" in a column.
pub const COLUMN_PLUS_N_DIP: f32 = 24.0;
pub const ICON_DIP: f32 = 16.0;
pub const RING_DIP: f32 = 16.0;
pub const IMAGE_DIP: f32 = 32.0;
/// The least a button takes, so that it is easy to hit.
pub const BUTTON_MIN_DIP: f32 = 24.0;
/// The least room the highlight of a button has left and right of its text:
/// half of the space to the next block.
const BUTTON_TEXT_ROOM_DIP: f32 = BLOCK_GAP_DIP / 2.0;
/// Room above and below the highlight of a slot, like taskbar buttons.
pub const HOVER_INSET_DIP: f32 = 4.0;
pub const DEFAULT_BAR_WIDTH_DIP: f32 = 32.0;
pub const BAR_HEIGHT_DIP: f32 = 4.0;
pub const SPARK_WIDTH_DIP: f32 = 32.0;
pub const SPARK_HEIGHT_DIP: f32 = 14.0;
pub const NORMAL_TEXT_DIP: f32 = 12.0;
pub const SMALL_TEXT_DIP: f32 = 9.0;
pub const PLUS_N_PAD_DIP: f32 = 8.0;
/// Minimum gap between the strip and the app buttons; applied by the caller
/// when it computes `Metrics::available_dip`.
pub const MIN_APP_GAP_DIP: f32 = 8.0;
/// Width of a slot with no output yet (loading dot, or error icon plus padding).
pub const EMPTY_SLOT_DIP: f32 = 24.0;
/// Frame rotation period when a widget does not set `rotate`.
pub const DEFAULT_ROTATE_SECS: u32 = 6;

/// Inner padding of the "+N" flyout around its rows.
pub const FLYOUT_PAD_DIP: f32 = 8.0;
/// Space between two flyout rows.
pub const FLYOUT_SPACING_DIP: f32 = 4.0;
/// The flyout is never narrower than this.
pub const FLYOUT_MIN_WIDTH_DIP: f32 = 160.0;
/// Rows shown at once; more scroll with the wheel.
pub const FLYOUT_MAX_ROWS: usize = 12;
/// Height of one flyout row.
pub const FLYOUT_ROW_DIP: f32 = 40.0;
/// Space between the flyout and the "+N" item.
pub const FLYOUT_GAP_DIP: f32 = 8.0;

/// DIPs to device pixels.
pub fn px(dip: f32, scale: f32) -> i32 {
    (dip * scale).round() as i32
}

/// Text measurement in DIPs. Task 8 implements it with DirectWrite.
pub trait Measure {
    fn text_width(&self, text: &str, size: TextSize) -> f32;
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Metrics {
    /// The taskbar is on the left or right edge of the screen.
    pub vertical: bool,
    /// How thick the taskbar is, in DIPs.
    pub height_dip: f32,
    /// dpi / 96.
    pub scale: f32,
    /// Free length along the taskbar in DIPs.
    pub available_dip: f32,
    /// Whether slots that rotate get dots.
    pub dots: bool,
}

impl Metrics {
    /// The width of the column the slots are stacked in, on a vertical
    /// taskbar.
    pub fn column(&self) -> Option<f32> {
        self.vertical.then_some(self.height_dip)
    }
}

/// Which instance and which of its frames to draw.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameRef {
    pub instance_id: String,
    pub widget_dir: Arc<PathBuf>,
    pub frame_index: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlacedSlot {
    pub slot_id: String,
    pub x_dip: f32,
    pub width_dip: f32,
    /// `None` while loading or when an error has nothing to show.
    pub frame: Option<FrameRef>,
    /// Dots show which of its frames or members is on screen.
    pub dots: bool,
    pub stale: bool,
    pub error: Option<String>,
}

/// The trailing "+N" item that stands for hidden slots.
#[derive(Debug, Clone, PartialEq)]
pub struct OverflowItem {
    pub x_dip: f32,
    pub width_dip: f32,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct StripLayout {
    pub width_dip: f32,
    pub items: Vec<PlacedSlot>,
    /// Slot ids hidden for lack of space.
    pub overflow: Vec<String>,
    /// Present exactly when `overflow` is not empty.
    pub overflow_item: Option<OverflowItem>,
}

/// Rotation positions plus the timers that drive them.
#[derive(Debug, Clone, Default)]
pub struct RotationState {
    /// Slot id to shown member index.
    pub group_index: HashMap<String, usize>,
    /// Instance id to shown frame index.
    pub frame_index: HashMap<String, usize>,
    /// The hovered slot, which does not rotate.
    pub paused_slot: Option<String>,
    group_at: HashMap<String, Instant>,
    frame_at: HashMap<String, Instant>,
    /// Group id to the instance id of its shown member. Members come and go
    /// by themselves, which changes the index of the others.
    group_shown: HashMap<String, String>,
    /// Instance id to the `key` of the output it last showed.
    keys: HashMap<String, Option<String>>,
}

/// Returns true when `period` has passed since the key's last advance, and
/// restarts the timer. A paused key never fires and keeps its timer fresh so
/// it does not jump the moment the pause ends.
fn due(
    at: &mut HashMap<String, Instant>,
    key: &str,
    now: Instant,
    period: Duration,
    paused: bool,
) -> bool {
    if paused {
        at.insert(key.to_string(), now);
        return false;
    }
    match at.get(key) {
        None => {
            at.insert(key.to_string(), now);
            false
        }
        Some(&t) => {
            if now.saturating_duration_since(t) >= period {
                at.insert(key.to_string(), now);
                true
            } else {
                false
            }
        }
    }
}

/// How long a frame shows, apart from the time its text needs to slide past.
fn frame_period(out: &Output) -> Duration {
    let secs = out.rotate.unwrap_or(DEFAULT_ROTATE_SECS).max(1);
    Duration::from_secs(u64::from(secs))
}

/// When the long text in the shown frame of an instance has slid past. The
/// next frame waits for that. `None` when nothing slides.
pub type SlideEnd<'a> = dyn Fn(&str, &Frame) -> Option<Instant> + 'a;

impl RotationState {
    pub fn tick(&mut self, model: &StripModel, now: Instant, slide: &SlideEnd) {
        for slot in &model.slots {
            let paused = self.paused_slot.as_deref() == Some(slot.id.as_str());
            match &slot.kind {
                SlotKind::Single {
                    instance_id, state, ..
                } => {
                    self.tick_frames(instance_id, state_output(state), now, paused, slide);
                }
                SlotKind::Group { interval, members } => {
                    let n = members.len();
                    if n == 0 {
                        self.group_index.remove(&slot.id);
                        continue;
                    }
                    let mut idx = self.group_index.get(&slot.id).copied().unwrap_or(0) % n;
                    if let Some(shown) = self.group_shown.get(&slot.id) {
                        match members.iter().position(|m| &m.instance_id == shown) {
                            Some(at) => idx = at,
                            // The one that takes its place gets a full turn.
                            None => {
                                self.group_at.insert(slot.id.clone(), now);
                            }
                        }
                    }
                    if n == 1 {
                        // Its turn starts when another member comes back.
                        self.group_at.remove(&slot.id);
                    } else if due(
                        &mut self.group_at,
                        &slot.id,
                        now,
                        Duration::from_secs(u64::from((*interval).max(1))),
                        paused,
                    ) {
                        idx = (idx + 1) % n;
                    }
                    self.group_index.insert(slot.id.clone(), idx);
                    let m = &members[idx];
                    self.group_shown
                        .insert(slot.id.clone(), m.instance_id.clone());
                    self.tick_frames(&m.instance_id, state_output(&m.state), now, paused, slide);
                }
            }
        }
        self.prune(model);
    }

    /// Steps a slot by `delta` (negative: backwards): a group to another
    /// member, otherwise the shown instance to another frame. Returns false
    /// when there is nothing to step to.
    pub fn advance(&mut self, slot_id: &str, delta: i32, model: &StripModel) -> bool {
        if delta == 0 {
            return false;
        }
        let Some(slot) = model.slots.iter().find(|s| s.id == slot_id) else {
            return false;
        };
        let step =
            |idx: usize, n: usize| (idx as i64 + i64::from(delta)).rem_euclid(n as i64) as usize;
        let (id, out) = match &slot.kind {
            SlotKind::Single {
                instance_id, state, ..
            } => (instance_id, state_output(state)),
            SlotKind::Group { members, .. } if members.len() > 1 => {
                let n = members.len();
                let idx = self.group_index.get(slot_id).copied().unwrap_or(0) % n;
                let idx = step(idx, n);
                self.group_index.insert(slot_id.to_string(), idx);
                self.group_shown
                    .insert(slot_id.to_string(), members[idx].instance_id.clone());
                return true;
            }
            SlotKind::Group { members, .. } => match members.first() {
                Some(m) => (&m.instance_id, state_output(&m.state)),
                None => return false,
            },
        };
        let n = out.map_or(0, |o| o.frames.len());
        if n < 2 {
            return false;
        }
        let idx = self.frame_index.get(id).copied().unwrap_or(0) % n;
        self.frame_index.insert(id.clone(), step(idx, n));
        true
    }

    /// When the next rotation is due: the earliest of every rotating key's
    /// last advance plus its period, as of the last `tick`. `None` when
    /// nothing rotates. Arming one timer for this instant lets an 8 s group
    /// next to a 6 s clock rotate at 8 s, not at the clock's 12 s tick.
    pub fn next_due(&self, model: &StripModel, slide: &SlideEnd) -> Option<Instant> {
        let mut due: Option<Instant> = None;
        let mut note = |at: Option<&Instant>, period: Duration, slide: Option<Instant>| {
            if let Some(t) = at {
                let d = (*t + period).max(slide.unwrap_or(*t));
                due = Some(due.map_or(d, |cur| cur.min(d)));
            }
        };
        let frame_times = |id: &str, out: Option<&Output>| {
            let out = out.filter(|o| o.frames.len() > 1)?;
            let index = self.frame_index.get(id).copied().unwrap_or(0) % out.frames.len();
            Some((frame_period(out), slide(id, &out.frames[index])))
        };
        for slot in &model.slots {
            match &slot.kind {
                SlotKind::Single {
                    instance_id, state, ..
                } => {
                    if let Some((period, slide)) = frame_times(instance_id, state_output(state)) {
                        note(self.frame_at.get(instance_id), period, slide);
                    }
                }
                SlotKind::Group { interval, members } if !members.is_empty() => {
                    if members.len() > 1 {
                        let period = Duration::from_secs(u64::from((*interval).max(1)));
                        note(self.group_at.get(&slot.id), period, None);
                    }
                    let idx = self.group_index.get(&slot.id).copied().unwrap_or(0) % members.len();
                    let m = &members[idx];
                    if let Some((period, slide)) =
                        frame_times(&m.instance_id, state_output(&m.state))
                    {
                        note(self.frame_at.get(&m.instance_id), period, slide);
                    }
                }
                SlotKind::Group { .. } => {}
            }
        }
        due
    }

    fn tick_frames(
        &mut self,
        id: &str,
        out: Option<&Output>,
        now: Instant,
        paused: bool,
        slide: &SlideEnd,
    ) {
        if let Some(o) = out {
            let last = self.keys.insert(id.to_string(), o.key.clone());
            if last.is_some_and(|k| k != o.key) {
                self.frame_index.remove(id);
                self.frame_at.insert(id.to_string(), now);
            }
        }
        let Some(out) = out.filter(|o| o.frames.len() > 1) else {
            self.frame_index.remove(id);
            self.frame_at.remove(id);
            return;
        };
        let n = out.frames.len();
        let mut idx = self.frame_index.get(id).copied().unwrap_or(0) % n;
        let period = match slide(id, &out.frames[idx]) {
            Some(end) if end > now => Duration::MAX,
            _ => frame_period(out),
        };
        if due(&mut self.frame_at, id, now, period, paused) {
            idx = (idx + 1) % n;
        }
        self.frame_index.insert(id.to_string(), idx);
    }

    /// Drop positions and timers for slots and instances that are gone.
    fn prune(&mut self, model: &StripModel) {
        let mut slots: Vec<&str> = Vec::new();
        let mut instances: Vec<&str> = Vec::new();
        for slot in &model.slots {
            slots.push(&slot.id);
            match &slot.kind {
                SlotKind::Single { instance_id, .. } => instances.push(instance_id),
                SlotKind::Group { members, .. } => {
                    instances.extend(members.iter().map(|m| m.instance_id.as_str()));
                }
            }
        }
        self.group_index.retain(|k, _| slots.contains(&k.as_str()));
        self.group_at.retain(|k, _| slots.contains(&k.as_str()));
        self.group_shown.retain(|k, _| slots.contains(&k.as_str()));
        self.frame_index
            .retain(|k, _| instances.contains(&k.as_str()));
        self.frame_at.retain(|k, _| instances.contains(&k.as_str()));
        self.keys.retain(|k, _| instances.contains(&k.as_str()));
    }
}

/// The output a state can show: `Ok`, `Stale`, or an error's leftover output.
pub(crate) fn state_output(state: &SlotState) -> Option<&Output> {
    let out = match state {
        SlotState::Loading => None,
        SlotState::Ok(o) | SlotState::Stale(o) => Some(o),
        SlotState::Error { last, .. } => last.as_ref(),
    };
    out.filter(|o| !o.frames.is_empty())
}

/// The width of what the block shows.
pub(crate) fn content_width(b: &Block, m: &dyn Measure) -> f32 {
    match b {
        Block::Text { width: Some(w), .. } => *w as f32,
        Block::Text { value, size, .. } => m.text_width(value, *size),
        Block::Icon { .. } => ICON_DIP,
        Block::Bar { width, .. } => width.map_or(DEFAULT_BAR_WIDTH_DIP, |w| w as f32),
        Block::Image { .. } => IMAGE_DIP,
        Block::Ring { .. } => RING_DIP,
        Block::Spark { width, .. } => width.map_or(SPARK_WIDTH_DIP, |w| w as f32),
        Block::Stack { top, bottom } => content_width(top, m).max(content_width(bottom, m)),
    }
}

/// `content_width`, for a button at least [`BUTTON_MIN_DIP`].
pub(crate) fn block_width(b: &Block, m: &dyn Measure) -> f32 {
    let width = content_width(b, m);
    match b.button() {
        Some(_) => width.max(BUTTON_MIN_DIP),
        None => width,
    }
}

/// How far the content of a block starts from its left edge when it takes
/// `width`: a button has its content in the middle.
pub(crate) fn content_inset(b: &Block, width: f32, m: &dyn Measure) -> f32 {
    ((width - content_width(b, m)) / 2.0).max(0.0)
}

fn frame_content_width(f: &Frame, m: &dyn Measure) -> f32 {
    let sum: f32 = f.blocks.iter().map(|b| block_width(b, m)).sum();
    let gaps = f.blocks.len().saturating_sub(1) as f32 * BLOCK_GAP_DIP;
    sum + gaps
}

/// Widest frame plus inner padding, so rotation does not jitter the strip.
fn output_width(o: &Output, m: &dyn Measure) -> f32 {
    let widest = o
        .frames
        .iter()
        .map(|f| frame_content_width(f, m))
        .fold(0.0, f32::max);
    widest + 2.0 * SLOT_PAD_DIP
}

/// One line of a slot in a column.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    /// The block of the frame it comes from.
    pub index: usize,
    pub block: Block,
    pub width: f32,
    pub height: f32,
}

/// The blocks of a frame as lines for a column `column` DIPs wide: a stack
/// becomes two lines, text that is too wide becomes small or continues on
/// the next line, and nothing is wider than the column.
pub fn lines(frame: &Frame, column: f32, m: &dyn Measure) -> Vec<Line> {
    fn flatten<'a>(b: &'a Block, out: &mut Vec<&'a Block>) {
        match b {
            Block::Stack { top, bottom } => {
                flatten(top, out);
                flatten(bottom, out);
            }
            _ => out.push(b),
        }
    }
    let max = (column - 2.0 * COLUMN_PAD_DIP).max(0.0);
    let mut blocks = Vec::new();
    for (index, b) in frame.blocks.iter().enumerate() {
        let mut parts = Vec::new();
        flatten(b, &mut parts);
        blocks.extend(parts.into_iter().map(|b| (index, b)));
    }
    blocks
        .into_iter()
        .flat_map(|(index, b)| wrap(b, max, m).into_iter().map(move |b| (index, b)))
        .map(|(index, mut block)| {
            let wide = block_width(&block, m) > max;
            match &mut block {
                Block::Text { width: Some(w), .. } if wide => *w = max as u32,
                Block::Text { size, .. } if wide => *size = TextSize::Small,
                Block::Bar { width, .. } | Block::Spark { width, .. } if wide => {
                    *width = Some(max as u32)
                }
                _ => {}
            }
            let height = match block {
                Block::Image { .. } => IMAGE_DIP.min(max),
                _ => line_height(&block),
            };
            let height = match block.button() {
                Some(_) => height.max(BUTTON_MIN_DIP),
                None => height,
            };
            Line {
                index,
                width: block_width(&block, m).min(max),
                height,
                block,
            }
        })
        .collect()
}

/// Splits text between words when it does not fit in `max` even when small.
/// Text with a width of its own and a button stay on one line.
fn wrap(b: &Block, max: f32, m: &dyn Measure) -> Vec<Block> {
    let Block::Text {
        value,
        color,
        size,
        width: None,
        action: None,
        ..
    } = b
    else {
        return vec![b.clone()];
    };
    let fits = |s: &str| m.text_width(s, TextSize::Small) <= max;
    if fits(value) {
        return vec![b.clone()];
    }
    let mut parts: Vec<String> = Vec::new();
    for word in value.split_whitespace() {
        let full = parts.len() == MAX_TEXT_LINES;
        match parts.last_mut() {
            Some(last) if full || fits(&format!("{last} {word}")) => {
                last.push(' ');
                last.push_str(word);
            }
            _ => parts.push(word.to_string()),
        }
    }
    let text = |value| Block::Text {
        value,
        color: *color,
        size: *size,
        width: None,
        scroll: false,
        action: None,
        label: None,
        disabled: false,
    };
    parts.into_iter().map(text).collect()
}

fn line_height(b: &Block) -> f32 {
    match b {
        Block::Text { size, .. } => match size {
            TextSize::Normal => 16.0,
            TextSize::Small => 12.0,
        },
        Block::Icon { .. } => ICON_DIP,
        Block::Bar { .. } => 2.0 * BAR_HEIGHT_DIP,
        Block::Image { .. } => IMAGE_DIP,
        Block::Ring { .. } => RING_DIP,
        Block::Spark { .. } => SPARK_HEIGHT_DIP,
        Block::Stack { top, bottom } => line_height(top) + LINE_GAP_DIP + line_height(bottom),
    }
}

/// The height of `lines` with the gaps between them.
pub fn lines_height(lines: &[Line]) -> f32 {
    let gaps = lines.len().saturating_sub(1) as f32 * LINE_GAP_DIP;
    lines.iter().map(|l| l.height).sum::<f32>() + gaps
}

/// Where the first of `lines` starts in a slot `height` tall: they are in the
/// middle, above its `dots` if it has them.
pub fn lines_top(lines: &[Line], height: f32, dots: bool) -> f32 {
    let dots = if dots { COLUMN_DOTS_DIP } else { 0.0 };
    (height - dots - lines_height(lines)) / 2.0
}

/// A slot's height in a column: its tallest frame plus padding, so rotation
/// does not jitter the strip, and room for the `dots` when it rotates.
fn slot_height(slot: &Slot, column: f32, dots: bool, m: &dyn Measure) -> f32 {
    let (outputs, members) = match &slot.kind {
        SlotKind::Single { state, .. } => (vec![state_output(state)], 1),
        SlotKind::Group { members, .. } => (
            members.iter().map(|mem| state_output(&mem.state)).collect(),
            members.len(),
        ),
    };
    let shown = || outputs.iter().copied().flatten();
    let tallest = shown()
        .flat_map(|o| &o.frames)
        .map(|f| lines_height(&lines(f, column, m)) + 2.0 * SLOT_PAD_DIP)
        .fold(0.0, f32::max);
    let rotates = members > 1 || shown().any(|o| o.frames.len() > 1);
    let dots = if dots && rotates {
        COLUMN_DOTS_DIP
    } else {
        0.0
    };
    tallest.max(EMPTY_SLOT_DIP) + dots
}

/// A slot's length along the taskbar; `column` as in [`Metrics::column`],
/// `dots` as in [`Metrics`].
fn slot_length(slot: &Slot, column: Option<f32>, dots: bool, m: &dyn Measure) -> f32 {
    match column {
        Some(w) => slot_height(slot, w, dots, m),
        None => slot_width(slot, m),
    }
}

fn slot_width(slot: &Slot, m: &dyn Measure) -> f32 {
    match &slot.kind {
        SlotKind::Single {
            state, max_width, ..
        } => {
            let w = state_output(state).map_or(EMPTY_SLOT_DIP, |o| output_width(o, m));
            max_width.map_or(w, |cap| w.min(cap as f32))
        }
        SlotKind::Group { members, .. } => members
            .iter()
            .filter_map(|mem| state_output(&mem.state))
            .map(|o| output_width(o, m))
            .reduce(f32::max)
            .unwrap_or(EMPTY_SLOT_DIP),
    }
}

fn place(slot: &Slot, x: f32, width: f32, rot: &RotationState, dots: bool) -> PlacedSlot {
    // The instance currently on show and whether the slot cycles members.
    let (shown, group_rotates) = match &slot.kind {
        SlotKind::Single {
            instance_id,
            widget_dir,
            state,
            ..
        } => (Some((instance_id, widget_dir, state)), false),
        SlotKind::Group { members, .. } if !members.is_empty() => {
            let idx = rot.group_index.get(&slot.id).copied().unwrap_or(0) % members.len();
            let m = &members[idx];
            (
                Some((&m.instance_id, &m.widget_dir, &m.state)),
                members.len() > 1,
            )
        }
        SlotKind::Group { .. } => (None, false),
    };
    let out = shown.and_then(|(_, _, state)| state_output(state));
    let frame = shown.and_then(|(id, dir, state)| {
        let o = state_output(state)?;
        Some(FrameRef {
            instance_id: id.clone(),
            widget_dir: Arc::clone(dir),
            frame_index: rot.frame_index.get(id).copied().unwrap_or(0) % o.frames.len(),
        })
    });
    let state = shown.map(|(_, _, s)| s);
    PlacedSlot {
        slot_id: slot.id.clone(),
        x_dip: x,
        width_dip: width,
        frame,
        dots: dots && (group_rotates || out.is_some_and(|o| o.frames.len() > 1)),
        stale: matches!(state, Some(SlotState::Stale(_))),
        error: match state {
            Some(SlotState::Error { message, .. }) => Some(message.clone()),
            _ => None,
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

/// A button of a shown frame, in DIPs from the top left of its slot.
#[derive(Debug, Clone, PartialEq)]
pub struct ButtonArea {
    /// Its place in `frame.blocks`.
    pub index: usize,
    /// What the highlight covers.
    pub drawn: Area,
    /// What a click has to be in. It reaches halfway into the space around
    /// the button, so that buttons next to each other leave none between them.
    pub target: Area,
}

/// How far the highlight of `b` goes beyond `width`, on each side: text
/// needs [`BUTTON_TEXT_ROOM_DIP`], unless it has that inside.
fn highlight_reach(b: &Block, width: f32, m: &dyn Measure) -> f32 {
    match b {
        Block::Text { .. } => (BUTTON_TEXT_ROOM_DIP - content_inset(b, width, m)).max(0.0),
        _ => 0.0,
    }
}

/// The buttons of a slot `width` x `height` DIPs. `column`: on a vertical
/// taskbar, where its blocks are lines; `dots`: it has dots below them.
pub fn button_areas(
    frame: &Frame,
    width: f32,
    height: f32,
    dots: bool,
    column: bool,
    m: &dyn Measure,
) -> Vec<ButtonArea> {
    if frame.blocks.iter().all(|b| b.button().is_none()) {
        return Vec::new();
    }
    let mut areas = Vec::new();
    if column {
        let lines = lines(frame, width, m);
        let mut y = lines_top(&lines, height, dots);
        for line in &lines {
            let bottom = y + line.height;
            if line.block.button().is_some() {
                // As wide as the highlight of the slot, or wider for its text.
                let reach = highlight_reach(&line.block, line.width, m);
                let left = match line.block {
                    Block::Text { .. } => (width - line.width) / 2.0 - reach,
                    _ => HOVER_INSET_DIP,
                };
                let left = left.clamp(0.0, HOVER_INSET_DIP);
                areas.push(ButtonArea {
                    index: line.index,
                    drawn: Area {
                        left,
                        top: y,
                        right: width - left,
                        bottom,
                    },
                    target: Area {
                        left: 0.0,
                        top: y - LINE_GAP_DIP / 2.0,
                        right: width,
                        bottom: bottom + LINE_GAP_DIP / 2.0,
                    },
                });
            }
            y = bottom + LINE_GAP_DIP;
        }
        return areas;
    }
    let end = width - SLOT_PAD_DIP;
    let mut x = SLOT_PAD_DIP;
    for (index, block) in frame.blocks.iter().enumerate() {
        if x >= end {
            break;
        }
        let wide = block_width(block, m);
        let right = x + wide;
        if block.button().is_some() {
            let reach = highlight_reach(block, wide, m);
            let drawn_right = right.min(end) + reach;
            areas.push(ButtonArea {
                index,
                drawn: Area {
                    left: x - reach,
                    top: HOVER_INSET_DIP,
                    right: drawn_right,
                    bottom: height - HOVER_INSET_DIP,
                },
                target: Area {
                    left: x - BLOCK_GAP_DIP / 2.0,
                    top: 0.0,
                    right: (right + BLOCK_GAP_DIP / 2.0).min(end).max(drawn_right),
                    bottom: height,
                },
            });
        }
        x = right + BLOCK_GAP_DIP;
    }
    areas
}

/// The button under the pointer, by its place in the shown frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ButtonMark {
    pub index: usize,
    pub pressed: bool,
}

/// What the pointer is on, for drawing.
#[derive(Debug, Clone, Copy, Default)]
pub struct Pointer<'a> {
    pub slot: Option<&'a str>,
    pub button: Option<ButtonMark>,
}

/// The button, disabled or not, at `x`, `y` DIPs from the slot's top left:
/// its place in the frame.
pub fn button_at(areas: &[ButtonArea], x: f32, y: f32) -> Option<usize> {
    let inside = |a: &Area| x >= a.left && x < a.right && y >= a.top && y < a.bottom;
    areas.iter().find(|b| inside(&b.target)).map(|b| b.index)
}

fn plus_text(count: usize) -> String {
    format!("+{count}")
}

fn plus_length(count: usize, column: Option<f32>, m: &dyn Measure) -> f32 {
    if column.is_some() {
        return COLUMN_PLUS_N_DIP;
    }
    m.text_width(&plus_text(count), TextSize::Normal) + PLUS_N_PAD_DIP
}

/// The length in DIPs the strip needs to show every slot; `column` as in
/// [`Metrics::column`], `dots` as in [`Metrics`].
pub fn full_length(model: &StripModel, column: Option<f32>, dots: bool, m: &dyn Measure) -> f32 {
    let lengths = model.slots.iter().map(|s| slot_length(s, column, dots, m));
    lengths.sum::<f32>() + model.slots.len().saturating_sub(1) as f32 * SLOT_GAP_DIP
}

pub fn layout(
    model: &StripModel,
    rot: &RotationState,
    metrics: &Metrics,
    m: &dyn Measure,
) -> StripLayout {
    let n = model.slots.len();
    let column = metrics.column();
    let mut items: Vec<PlacedSlot> = Vec::new();
    let mut overflow: Vec<String> = Vec::new();
    let mut used = 0.0_f32;

    for (i, slot) in model.slots.iter().enumerate() {
        let w = slot_length(slot, column, metrics.dots, m);
        let gap = if items.is_empty() { 0.0 } else { SLOT_GAP_DIP };
        let remaining = n - i - 1;
        // Keep room for "+N" when slots would still follow this one.
        let reserve = if remaining > 0 {
            SLOT_GAP_DIP + plus_length(remaining, column, m)
        } else {
            0.0
        };
        if used + gap + w + reserve <= metrics.available_dip {
            items.push(place(slot, used + gap, w, rot, metrics.dots));
            used += gap + w;
        } else {
            overflow = model.slots[i..].iter().map(|s| s.id.clone()).collect();
            break;
        }
    }

    let overflow_item = if overflow.is_empty() {
        None
    } else {
        let gap = if items.is_empty() { 0.0 } else { SLOT_GAP_DIP };
        let width = plus_length(overflow.len(), column, m);
        let item = OverflowItem {
            x_dip: used + gap,
            width_dip: width,
            text: plus_text(overflow.len()),
        };
        used += gap + width;
        Some(item)
    };

    // Not even "+N" fits: show nothing (the strip hides at width 0) rather
    // than draw over the app buttons. The slack absorbs float rounding.
    if used > metrics.available_dip + 0.01 {
        return StripLayout::default();
    }

    StripLayout {
        width_dip: used,
        items,
        overflow,
        overflow_item,
    }
}

/// What the pointer is over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hit {
    Slot(String),
    Overflow,
}

/// The slot or "+N" item at `x_dip` along the strip; `None` in the gaps
/// between them and outside the strip.
pub fn hit_test(layout: &StripLayout, x_dip: f32) -> Option<Hit> {
    let inside = |x: f32, w: f32| x_dip >= x && x_dip < x + w;
    if let Some(p) = layout.items.iter().find(|p| inside(p.x_dip, p.width_dip)) {
        return Some(Hit::Slot(p.slot_id.clone()));
    }
    layout
        .overflow_item
        .as_ref()
        .filter(|o| inside(o.x_dip, o.width_dip))
        .map(|_| Hit::Overflow)
}

/// The screen edge the taskbar sits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Top,
    Bottom,
    Left,
    Right,
}

/// True for a taskbar on the left or right edge of the screen.
pub fn is_vertical(taskbar: &RECT) -> bool {
    taskbar.bottom - taskbar.top > taskbar.right - taskbar.left
}

/// The edge of `monitor` that `taskbar` is closer to.
pub fn taskbar_edge(taskbar: RECT, monitor: RECT) -> Edge {
    if is_vertical(&taskbar) {
        return if taskbar.left - monitor.left < monitor.right - taskbar.right {
            Edge::Left
        } else {
            Edge::Right
        };
    }
    if taskbar.top - monitor.top < monitor.bottom - taskbar.bottom {
        Edge::Top
    } else {
        Edge::Bottom
    }
}

/// The flyout's width for rows `rows` DIPs wide: the widest row plus
/// padding, at least [`FLYOUT_MIN_WIDTH_DIP`].
pub fn flyout_width_dip(rows: &[f32]) -> f32 {
    let widest = rows.iter().copied().fold(0.0, f32::max);
    (widest + 2.0 * FLYOUT_PAD_DIP).max(FLYOUT_MIN_WIDTH_DIP)
}

/// Where the "+N" flyout goes.
#[derive(Debug, Clone, PartialEq)]
pub struct FlyoutGeometry {
    /// The window in screen pixels.
    pub rect: RECT,
    /// The visible rows in client pixels, top to bottom; at most
    /// [`FLYOUT_MAX_ROWS`].
    pub rows: Vec<RECT>,
}

/// Lays out the flyout for rows `rows` DIPs wide: stacked with
/// [`FLYOUT_PAD_DIP`] around them and [`FLYOUT_SPACING_DIP`] between them,
/// as wide as the widest row plus padding (at least
/// [`FLYOUT_MIN_WIDTH_DIP`]), [`FLYOUT_GAP_DIP`] above the anchor for a
/// bottom taskbar (below it for a top one), right-aligned to it and kept
/// inside `work`. For a vertical taskbar it opens sideways, towards the
/// middle of the screen, with its bottom at the anchor's. `anchor` is the
/// "+N" item in screen pixels.
pub fn flyout_geometry(
    rows: &[f32],
    row_height_dip: f32,
    scale: f32,
    anchor: RECT,
    work: RECT,
    taskbar_edge: Edge,
) -> FlyoutGeometry {
    let shown = rows.len().min(FLYOUT_MAX_ROWS);
    let width_dip = flyout_width_dip(rows);
    let height_dip = 2.0 * FLYOUT_PAD_DIP
        + shown as f32 * row_height_dip
        + shown.saturating_sub(1) as f32 * FLYOUT_SPACING_DIP;
    let (w, h) = (px(width_dip, scale), px(height_dip, scale));
    let gap = px(FLYOUT_GAP_DIP, scale);

    // Right-aligned to the anchor, then shifted inside the work area (its
    // left edge wins when the flyout is wider than the work area).
    let left = match taskbar_edge {
        Edge::Top | Edge::Bottom => anchor.right - w,
        Edge::Left => anchor.right + gap,
        Edge::Right => anchor.left - gap - w,
    };
    let left = left.min(work.right - w).max(work.left);
    let top = match taskbar_edge {
        Edge::Bottom => (anchor.top - gap - h).max(work.top),
        Edge::Top => (anchor.bottom + gap).min(work.bottom - h).max(work.top),
        Edge::Left | Edge::Right => (anchor.bottom - h).min(work.bottom - h).max(work.top),
    };
    let row_rects = (0..shown)
        .map(|i| {
            let y = FLYOUT_PAD_DIP + i as f32 * (row_height_dip + FLYOUT_SPACING_DIP);
            RECT {
                left: px(FLYOUT_PAD_DIP, scale),
                top: px(y, scale),
                right: px(width_dip - FLYOUT_PAD_DIP, scale),
                bottom: px(y + row_height_dip, scale),
            }
        })
        .collect();
    FlyoutGeometry {
        rect: RECT {
            left,
            top,
            right: left + w,
            bottom: top + h,
        },
        rows: row_rects,
    }
}

/// The hidden slots `overflow` as flyout rows, in that order: placed like
/// strip slots, at x 0 with their strip width. `dots` as in [`Metrics`].
pub fn flyout_rows(
    model: &StripModel,
    rot: &RotationState,
    overflow: &[String],
    dots: bool,
    m: &dyn Measure,
) -> Vec<PlacedSlot> {
    overflow
        .iter()
        .filter_map(|id| model.slots.iter().find(|s| &s.id == id))
        .map(|slot| place(slot, 0.0, slot_width(slot, m), rot, dots))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::display::Color;
    use crate::strip::model::Member;

    struct Fake;
    impl Measure for Fake {
        fn text_width(&self, text: &str, _size: TextSize) -> f32 {
            text.chars().count() as f32 * 7.0
        }
    }

    fn text(s: &str) -> Block {
        Block::Text {
            value: s.into(),
            color: Color::Default,
            size: TextSize::Normal,
            width: None,
            scroll: false,
            action: None,
            label: None,
            disabled: false,
        }
    }

    fn frame(blocks: Vec<Block>) -> Frame {
        Frame {
            blocks,
            tooltip: None,
            key: None,
        }
    }

    fn out(texts: &[&str]) -> Output {
        Output {
            frames: texts.iter().map(|t| frame(vec![text(t)])).collect(),
            rotate: None,
            key: None,
            hide: None,
        }
    }

    fn no_slide(_: &str, _: &Frame) -> Option<Instant> {
        None
    }

    fn dir() -> Arc<PathBuf> {
        Arc::new(PathBuf::from("w"))
    }

    fn single(id: &str, state: SlotState, max_width: Option<u32>) -> Slot {
        Slot {
            id: id.into(),
            kind: SlotKind::Single {
                instance_id: id.into(),
                widget_dir: dir(),
                state,
                max_width,
            },
        }
    }

    fn member(id: &str, state: SlotState) -> Member {
        Member {
            instance_id: id.into(),
            widget_dir: dir(),
            state,
        }
    }

    fn group(id: &str, interval: u32, members: Vec<Member>) -> Slot {
        Slot {
            id: id.into(),
            kind: SlotKind::Group { interval, members },
        }
    }

    fn model(slots: Vec<Slot>) -> StripModel {
        StripModel {
            slots,
            generation: 1,
            ran_at: Default::default(),
        }
    }

    fn metrics(available: f32) -> Metrics {
        Metrics {
            vertical: false,
            height_dip: 48.0,
            scale: 1.0,
            available_dip: available,
            dots: true,
        }
    }

    fn run(m: &StripModel, available: f32) -> StripLayout {
        layout(m, &RotationState::default(), &metrics(available), &Fake)
    }

    fn btc(id: &str) -> Slot {
        single(id, SlotState::Ok(out(&["BTC $67,120"])), None)
    }

    #[test]
    fn single_text_slot_width() {
        let l = run(&model(vec![btc("s1")]), 500.0);
        assert_eq!(l.items.len(), 1);
        assert_eq!(l.items[0].width_dip, 85.0);
        assert_eq!(l.items[0].x_dip, 0.0);
        assert_eq!(l.width_dip, 85.0);
        assert!(l.overflow.is_empty());
    }

    #[test]
    fn full_width_is_the_width_with_room_to_spare() {
        for m in [
            model(vec![]),
            model(vec![btc("s1")]),
            model(vec![btc("s1"), btc("s2"), btc("s3")]),
        ] {
            let full = full_length(&m, None, true, &Fake);
            assert_eq!(full, run(&m, 5000.0).width_dip);
            assert!(run(&m, full).overflow.is_empty());
        }
    }

    /// `run` on a vertical taskbar 48 DIPs wide.
    fn run_column(m: &StripModel, available: f32) -> StripLayout {
        let metrics = Metrics {
            vertical: true,
            ..metrics(available)
        };
        layout(m, &RotationState::default(), &metrics, &Fake)
    }

    fn icon() -> Block {
        Block::Icon {
            name: Some("sun".into()),
            src: None,
            tint: false,
            color: Color::Default,
            action: None,
            label: None,
            disabled: false,
        }
    }

    fn frames(frames: Vec<Frame>) -> SlotState {
        SlotState::Ok(Output {
            frames,
            rotate: None,
            key: None,
            hide: None,
        })
    }

    #[test]
    fn a_column_puts_the_parts_of_a_widget_on_their_own_lines() {
        let stack = Block::Stack {
            top: Box::new(text("ab")),
            bottom: Box::new(text("abcdefgh")),
        };
        let bar = Block::Bar {
            value: 0.5,
            color: Color::Default,
            width: Some(100),
            per_second: 0.0,
        };
        let f = frame(vec![icon(), stack, bar]);
        let l = lines(&f, 48.0, &Fake);
        let sizes: Vec<(f32, f32)> = l.iter().map(|l| (l.width, l.height)).collect();
        // The 56 wide text turns small and is cut to the 44 there are.
        let want = [(16.0, 16.0), (14.0, 16.0), (44.0, 12.0), (44.0, 8.0)];
        assert_eq!(sizes, want);
        let m = model(vec![single("a", frames(vec![f]), None)]);
        // The lines, 3 gaps of 2 and padding 8.
        assert_eq!(run_column(&m, 500.0).items[0].width_dip, 66.0);
    }

    #[test]
    fn a_line_has_its_own_width_and_fits_a_column() {
        let spark = |width| Block::Spark {
            values: vec![0.0, 1.0],
            color: Color::Default,
            width,
            min: None,
            max: None,
            points: None,
        };
        assert_eq!(content_width(&spark(None), &Fake), SPARK_WIDTH_DIP);
        assert_eq!(content_width(&spark(Some(54)), &Fake), 54.0);
        let l = lines(&frame(vec![spark(Some(54))]), 48.0, &Fake);
        assert_eq!((l[0].width, l[0].height), (44.0, SPARK_HEIGHT_DIP));
        assert_eq!(content_width(&l[0].block, &Fake), 44.0);
    }

    #[test]
    fn long_text_in_a_column_continues_on_the_next_line() {
        let shown = |s: &str| -> Vec<String> {
            lines(&frame(vec![text(s)]), 48.0, &Fake)
                .into_iter()
                .map(|l| match l.block {
                    Block::Text { value, .. } => value,
                    b => panic!("not text: {b:?}"),
                })
                .collect()
        };
        assert_eq!(shown("Amsterdam 10:37"), ["Amsterdam", "10:37"]);
        assert_eq!(shown("ab cd"), ["ab cd"]);
        // Three lines at most; the last one is cut off.
        let long = shown("aaaaaaaa bbbbbbbb cccccccc dddddddd");
        assert_eq!(long, ["aaaaaaaa", "bbbbbbbb", "cccccccc dddddddd"]);
    }

    fn wide_text(s: &str, width: u32) -> Block {
        Block::Text {
            value: s.into(),
            color: Color::Default,
            size: TextSize::Normal,
            width: Some(width),
            scroll: false,
            action: None,
            label: None,
            disabled: false,
        }
    }

    #[test]
    fn text_with_a_width_is_that_wide() {
        assert_eq!(block_width(&wide_text("ab", 90), &Fake), 90.0);
        assert_eq!(block_width(&wide_text(&"ab ".repeat(20), 90), &Fake), 90.0);
    }

    #[test]
    fn text_with_a_width_stays_on_one_line_in_a_column() {
        let f = frame(vec![wide_text("a long title that does not fit", 90)]);
        let l = lines(&f, 48.0, &Fake);
        assert_eq!(l.len(), 1);
        assert_eq!((l[0].width, l[0].height), (44.0, 16.0));
        assert!(matches!(
            l[0].block,
            Block::Text {
                size: TextSize::Normal,
                ..
            }
        ));
    }

    #[test]
    fn an_image_is_32_wide_and_high() {
        let image = Block::Image {
            src: None,
            action: None,
            label: None,
            disabled: false,
        };
        assert_eq!(block_width(&image, &Fake), 32.0);
        assert_eq!(line_height(&image), 32.0);
        let f = frame(vec![image]);
        let size = |column| {
            let l = lines(&f, column, &Fake);
            (l[0].width, l[0].height)
        };
        assert_eq!(size(48.0), (32.0, 32.0));
        assert_eq!(size(30.0), (26.0, 26.0));
    }

    /// `b` as a button.
    fn button(mut b: Block) -> Block {
        if let Block::Text { action, label, .. }
        | Block::Icon { action, label, .. }
        | Block::Image { action, label, .. } = &mut b
        {
            (*action, *label) = (Some("a".into()), Some("Do it".into()));
        }
        b
    }

    fn area(left: f32, top: f32, right: f32, bottom: f32) -> Area {
        Area {
            left,
            top,
            right,
            bottom,
        }
    }

    /// Two icon buttons and a text.
    fn with_two_buttons() -> Frame {
        frame(vec![button(icon()), button(icon()), text("abc")])
    }

    #[test]
    fn a_button_is_at_least_24_wide() {
        assert_eq!(block_width(&icon(), &Fake), 16.0);
        assert_eq!(block_width(&button(icon()), &Fake), 24.0);
        assert_eq!(content_width(&button(icon()), &Fake), 16.0);
        assert_eq!(block_width(&button(text("ab")), &Fake), 24.0);
        assert_eq!(block_width(&button(text("abcd")), &Fake), 28.0);
        let image = Block::Image {
            src: None,
            action: None,
            label: None,
            disabled: false,
        };
        assert_eq!(block_width(&button(image), &Fake), 32.0);
    }

    #[test]
    fn buttons_next_to_each_other_leave_no_dead_space() {
        let areas = button_areas(&with_two_buttons(), 94.0, 48.0, false, false, &Fake);
        let want = [
            ButtonArea {
                index: 0,
                drawn: area(4.0, 4.0, 28.0, 44.0),
                target: area(2.0, 0.0, 30.0, 48.0),
            },
            ButtonArea {
                index: 1,
                drawn: area(32.0, 4.0, 56.0, 44.0),
                target: area(30.0, 0.0, 58.0, 48.0),
            },
        ];
        assert_eq!(areas, want);
        assert_eq!(button_at(&areas, 29.9, 0.0), Some(0));
        assert_eq!(button_at(&areas, 30.0, 47.9), Some(1));
        assert_eq!(button_at(&areas, 1.0, 20.0), None);
    }

    #[test]
    fn a_button_is_found_by_its_place_in_the_frame() {
        let f = frame(vec![text("abc"), button(icon())]);
        let areas = button_areas(&f, 100.0, 48.0, false, false, &Fake);
        assert_eq!(button_at(&areas, 40.0, 20.0), Some(1));
        let areas = button_areas(&f, 48.0, 60.0, false, true, &Fake);
        assert_eq!(button_at(&areas, 24.0, 40.0), Some(1));
    }

    #[test]
    fn the_text_beside_a_button_is_no_button() {
        let areas = button_areas(&with_two_buttons(), 94.0, 48.0, false, false, &Fake);
        assert_eq!(button_at(&areas, 70.0, 20.0), None);
    }

    #[test]
    fn a_cut_off_button_keeps_its_visible_part() {
        let areas = button_areas(&with_two_buttons(), 40.0, 48.0, false, false, &Fake);
        assert_eq!(areas.len(), 2);
        assert_eq!(areas[1].target, area(30.0, 0.0, 36.0, 48.0));
        assert_eq!(areas[1].drawn, area(32.0, 4.0, 36.0, 44.0));
        let areas = button_areas(&with_two_buttons(), 32.0, 48.0, false, false, &Fake);
        assert_eq!(areas.len(), 1);
    }

    /// The highlight has room beside the text, and the pointer is on the
    /// button everywhere in it.
    #[test]
    fn the_highlight_of_a_text_button_has_room_around_the_text() {
        let f = frame(vec![
            button(icon()),
            button(text("abcd")),
            button(text("efgh")),
        ]);
        let areas = button_areas(&f, 96.0, 48.0, false, false, &Fake);
        // The icon has room already.
        assert_eq!(areas[0].drawn, area(4.0, 4.0, 28.0, 44.0));
        assert_eq!(areas[1].drawn, area(30.0, 4.0, 62.0, 44.0));
        assert_eq!(areas[1].target, area(30.0, 0.0, 62.0, 48.0));
        // Up to the padding at the end of the slot.
        assert_eq!(areas[2].drawn, area(62.0, 4.0, 94.0, 44.0));
        assert_eq!(areas[2].target, area(62.0, 0.0, 94.0, 48.0));
        // Cut off in the middle of the second text.
        let areas = button_areas(&f, 84.0, 48.0, false, false, &Fake);
        assert_eq!(areas[2].drawn, area(62.0, 4.0, 82.0, 44.0));
        assert_eq!(areas[2].target, area(62.0, 0.0, 82.0, 48.0));
    }

    #[test]
    fn a_short_text_button_keeps_the_highlight_of_an_icon() {
        // 14 wide in the middle of 24.
        let f = frame(vec![button(text("ab"))]);
        let areas = button_areas(&f, 32.0, 48.0, false, false, &Fake);
        assert_eq!(areas[0].drawn, area(4.0, 4.0, 28.0, 44.0));
        // 23 of 24: half a pixel of room on each side is there.
        let mut wide = button(text("ab"));
        if let Block::Text { width, .. } = &mut wide {
            *width = Some(23);
        }
        let areas = button_areas(&frame(vec![wide]), 32.0, 48.0, false, false, &Fake);
        assert_eq!(areas[0].drawn, area(2.5, 4.0, 29.5, 44.0));
    }

    #[test]
    fn a_wide_text_button_in_a_column_has_room_too() {
        let drawn = |s: &str| {
            let f = frame(vec![button(text(s))]);
            button_areas(&f, 48.0, 32.0, false, true, &Fake)[0].drawn
        };
        assert_eq!(drawn("ab"), area(4.0, 4.0, 44.0, 28.0));
        // 42 wide, and as wide as a line can be: up to the edge.
        assert_eq!(drawn("abcdef"), area(1.0, 4.0, 47.0, 28.0));
        assert_eq!(drawn("several quite longwords"), area(0.0, 4.0, 48.0, 28.0));
    }

    #[test]
    fn buttons_in_a_column_have_their_own_lines() {
        let f = frame(vec![button(icon()), button(icon())]);
        let slot = single("s1", frames(vec![f.clone()]), None);
        assert_eq!(slot_height(&slot, 48.0, true, &Fake), 58.0);
        let areas = button_areas(&f, 48.0, 58.0, false, true, &Fake);
        assert_eq!(areas[0].target, area(0.0, 3.0, 48.0, 29.0));
        assert_eq!(areas[1].target, area(0.0, 29.0, 48.0, 55.0));
        assert_eq!(areas[0].drawn, area(4.0, 4.0, 44.0, 28.0));
        // The dots of a rotating slot push them up.
        let areas = button_areas(&f, 48.0, 64.0, true, true, &Fake);
        assert_eq!(areas[0].target, area(0.0, 3.0, 48.0, 29.0));
    }

    #[test]
    fn a_text_button_in_a_column_stays_on_one_line() {
        let long = "several quite longwords";
        assert!(lines(&frame(vec![text(long)]), 48.0, &Fake).len() > 1);
        let l = lines(&frame(vec![icon(), button(text(long))]), 48.0, &Fake);
        assert_eq!(l.len(), 2);
        assert_eq!((l[1].index, l[1].width, l[1].height), (1, 44.0, 24.0));
        assert!(l[1].block.button().is_some());
    }

    #[test]
    fn a_column_stacks_slots_and_folds_the_rest() {
        let slot = |id| single(id, frames(vec![frame(vec![icon(), text("ab")])]), None);
        let m = model(vec![slot("a"), slot("b"), slot("c")]);
        // Each slot is 16 + 2 + 16 + 8 = 42 tall.
        assert_eq!(full_length(&m, Some(48.0), true, &Fake), 150.0);
        let l = run_column(&m, 149.0);
        assert_eq!(l.overflow, ["c"]);
        assert_eq!((l.items[1].x_dip, l.items[1].width_dip), (54.0, 42.0));
        let plus = l.overflow_item.as_ref().unwrap();
        assert_eq!((plus.x_dip, plus.width_dip), (108.0, 24.0));
        assert_eq!(hit_test(&l, 60.0), Some(Hit::Slot("b".into())));
        assert!(run_column(&m, 150.0).overflow.is_empty());
    }

    #[test]
    fn a_rotating_slot_in_a_column_is_as_tall_as_its_tallest_frame() {
        let f = |n| frame(vec![icon(); n]);
        let m = model(vec![single("a", frames(vec![f(1), f(2)]), None)]);
        // 16 + 2 + 16 + 8, and 6 for the dots.
        assert_eq!(run_column(&m, 500.0).items[0].width_dip, 48.0);
        let empty = model(vec![single("a", SlotState::Loading, None)]);
        assert_eq!(run_column(&empty, 500.0).items[0].width_dip, 24.0);
    }

    /// A widget with two frames and a group of two, on a taskbar that is
    /// `vertical` or not.
    fn rotating(vertical: bool, dots: bool) -> (StripModel, StripLayout) {
        let f = |n| frame(vec![icon(); n]);
        let m = model(vec![
            single("a", frames(vec![f(1), f(2)]), None),
            group(
                "g",
                5,
                vec![
                    member("b", frames(vec![f(2)])),
                    member("c", frames(vec![f(1)])),
                ],
            ),
        ]);
        let metrics = Metrics {
            vertical,
            dots,
            ..metrics(500.0)
        };
        let l = layout(&m, &RotationState::default(), &metrics, &Fake);
        (m, l)
    }

    #[test]
    fn without_dots_no_slot_has_them() {
        for vertical in [false, true] {
            let has = |dots| rotating(vertical, dots).1.items.into_iter().map(|p| p.dots);
            assert!(has(true).all(|d| d), "{vertical}");
            assert!(has(false).all(|d| !d), "{vertical}");
        }
        let (m, _) = rotating(false, true);
        let ids = ["a".to_string(), "g".to_string()];
        for dots in [true, false] {
            let rows = flyout_rows(&m, &RotationState::default(), &ids, dots, &Fake);
            assert_eq!([rows[0].dots, rows[1].dots], [dots, dots]);
        }
    }

    #[test]
    fn a_slot_keeps_no_room_for_dots_it_does_not_have() {
        let lengths = |vertical, dots| {
            let (m, l) = rotating(vertical, dots);
            let column = vertical.then_some(48.0);
            assert_eq!(full_length(&m, column, dots, &Fake), l.width_dip);
            [l.items[0].width_dip, l.items[1].width_dip]
        };
        // 16 + 2 + 16 + 8, and 6 for the dots.
        assert_eq!(lengths(true, true), [48.0, 48.0]);
        assert_eq!(lengths(true, false), [42.0, 42.0]);
        // On a horizontal taskbar they take no room.
        assert_eq!(lengths(false, true), lengths(false, false));
    }

    #[test]
    fn blocks_icons_bars_and_stacks_add_up() {
        let f = frame(vec![
            Block::Icon {
                name: Some("sun".into()),
                src: None,
                tint: false,
                color: Color::Default,
                action: None,
                label: None,
                disabled: false,
            },
            Block::Bar {
                value: 0.5,
                color: Color::Default,
                width: None,
                per_second: 0.0,
            },
            Block::Stack {
                top: Box::new(text("ab")),
                bottom: Box::new(text("abcd")),
            },
        ]);
        let o = Output {
            frames: vec![f],
            rotate: None,
            key: None,
            hide: None,
        };
        // 16 + 32 + 28 (widest of stack) + 2 gaps of 4 + padding 8.
        let l = run(&model(vec![single("a", SlotState::Ok(o), None)]), 500.0);
        assert_eq!(l.items[0].width_dip, 92.0);
    }

    #[test]
    fn empty_states_are_24_wide() {
        let m = model(vec![
            single("l", SlotState::Loading, None),
            single(
                "e",
                SlotState::Error {
                    message: "boom".into(),
                    last: None,
                },
                None,
            ),
        ]);
        let l = run(&m, 500.0);
        assert_eq!(l.items[0].width_dip, 24.0);
        assert!(l.items[0].frame.is_none());
        assert_eq!(l.items[1].width_dip, 24.0);
        assert_eq!(l.items[1].error.as_deref(), Some("boom"));
        assert!(l.items[1].frame.is_none());
        assert_eq!(l.items[1].x_dip, 36.0);
    }

    #[test]
    fn stale_flag_is_set() {
        let m = model(vec![single("s", SlotState::Stale(out(&["x"])), None)]);
        let l = run(&m, 500.0);
        assert!(l.items[0].stale);
        assert!(l.items[0].frame.is_some());
    }

    #[test]
    fn group_width_is_widest_member() {
        let g = group(
            "g",
            5,
            vec![
                member("a", SlotState::Ok(out(&["ab"]))),
                member("b", SlotState::Ok(out(&["abcdefghij"]))),
                member("c", SlotState::Loading),
            ],
        );
        let l = run(&model(vec![g]), 500.0);
        assert_eq!(l.items[0].width_dip, 78.0);
        assert!(l.items[0].dots);
    }

    #[test]
    fn group_without_output_is_loading_width() {
        let g = group("g", 5, vec![member("a", SlotState::Loading)]);
        let l = run(&model(vec![g]), 500.0);
        assert_eq!(l.items[0].width_dip, 24.0);
        assert!(l.items[0].frame.is_none());
    }

    #[test]
    fn multi_frame_width_is_widest_frame() {
        let s = single("s", SlotState::Ok(out(&["ab", "abcdef", "abc"])), None);
        let l = run(&model(vec![s]), 500.0);
        assert_eq!(l.items[0].width_dip, 50.0);
        assert!(l.items[0].dots);
    }

    #[test]
    fn overflow_hides_from_end_of_order() {
        let m = model(vec![btc("s1"), btc("s2"), btc("s3")]);
        let l = run(&m, 150.0);
        let ids: Vec<_> = l.items.iter().map(|p| p.slot_id.as_str()).collect();
        assert_eq!(ids, ["s1"]);
        assert_eq!(l.overflow, ["s2", "s3"]);
        let plus = l.overflow_item.expect("plus item");
        assert_eq!(plus.text, "+2");
        assert_eq!(plus.width_dip, 22.0);
        assert_eq!(plus.x_dip, 97.0);
        assert_eq!(l.width_dip, 119.0);
    }

    #[test]
    fn no_overflow_item_when_all_fit() {
        let m = model(vec![btc("s1"), btc("s2")]);
        let l = run(&m, 182.0);
        assert_eq!(l.items.len(), 2);
        assert!(l.overflow.is_empty());
        assert!(l.overflow_item.is_none());
        assert_eq!(l.width_dip, 182.0);
    }

    #[test]
    fn plus_n_space_is_reserved() {
        // Two slots fit alone (182) but a third would need "+1" too.
        let m = model(vec![btc("s1"), btc("s2"), btc("s3")]);
        let l = run(&m, 190.0);
        assert_eq!(l.items.len(), 1);
        assert_eq!(l.overflow, ["s2", "s3"]);
    }

    #[test]
    fn zero_available_space_shows_nothing() {
        // Not even "+N" fits: the strip must not cover the app buttons.
        let m = model(vec![btc("s1"), btc("s2")]);
        let l = run(&m, 0.0);
        assert_eq!(l, StripLayout::default());
        assert_eq!(l.width_dip, 0.0);
    }

    #[test]
    fn plus_n_alone_shows_only_when_it_fits() {
        // "+2" is 22 wide with the fake measure.
        let m = model(vec![btc("s1"), btc("s2")]);
        assert_eq!(run(&m, 21.0), StripLayout::default());
        let l = run(&m, 22.0);
        assert!(l.items.is_empty());
        assert_eq!(l.overflow, ["s1", "s2"]);
        let plus = l.overflow_item.expect("plus item");
        assert_eq!(plus.x_dip, 0.0);
        assert_eq!(plus.text, "+2");
        assert!(l.width_dip <= 22.0);
    }

    #[test]
    fn max_width_ellipsizes() {
        let s = single("s", SlotState::Ok(out(&["BTC $67,120"])), Some(40));
        let l = run(&model(vec![s]), 500.0);
        assert_eq!(l.items[0].width_dip, 40.0);
    }

    #[test]
    fn layout_scales_with_dpi() {
        let m = model(vec![btc("s1")]);
        let a = layout(
            &m,
            &RotationState::default(),
            &Metrics {
                scale: 1.5,
                ..metrics(500.0)
            },
            &Fake,
        );
        let b = run(&m, 500.0);
        assert_eq!(a.width_dip, b.width_dip);
        assert_eq!(px(a.width_dip, 1.5), 128);
        assert_eq!(px(a.items[0].width_dip, 1.0), 85);
    }

    #[test]
    fn rotation_advances_and_pauses_on_hover() {
        let g = group(
            "g",
            5,
            vec![
                member("a", SlotState::Ok(out(&["one"]))),
                member("b", SlotState::Ok(out(&["two"]))),
            ],
        );
        let m = model(vec![g]);
        let mut rot = RotationState::default();
        let t0 = Instant::now();
        let secs = |s: u64| t0 + Duration::from_secs(s);
        let shown = |rot: &RotationState| {
            layout(&m, rot, &metrics(500.0), &Fake).items[0]
                .frame
                .clone()
                .unwrap()
                .instance_id
        };

        rot.tick(&m, t0, &no_slide);
        assert_eq!(shown(&rot), "a");
        rot.tick(&m, secs(4), &no_slide);
        assert_eq!(shown(&rot), "a");
        rot.tick(&m, secs(5), &no_slide);
        assert_eq!(shown(&rot), "b");

        rot.paused_slot = Some("g".into());
        rot.tick(&m, secs(10), &no_slide);
        rot.tick(&m, secs(20), &no_slide);
        assert_eq!(shown(&rot), "b");

        // The timer restarts on unpause instead of firing at once.
        rot.paused_slot = None;
        rot.tick(&m, secs(21), &no_slide);
        assert_eq!(shown(&rot), "b");
        rot.tick(&m, secs(25), &no_slide);
        assert_eq!(shown(&rot), "a");
    }

    #[test]
    fn frames_rotate_with_default_and_custom_period() {
        let mut slow = out(&["a", "b", "c"]);
        let mut fast = out(&["x", "y"]);
        fast.rotate = Some(2);
        slow.rotate = None;
        let m = model(vec![
            single("slow", SlotState::Ok(slow), None),
            single("fast", SlotState::Ok(fast), None),
        ]);
        let mut rot = RotationState::default();
        let t0 = Instant::now();
        rot.tick(&m, t0, &no_slide);
        rot.tick(&m, t0 + Duration::from_secs(2), &no_slide);
        assert_eq!(rot.frame_index["fast"], 1);
        assert_eq!(rot.frame_index["slow"], 0);
        rot.tick(&m, t0 + Duration::from_secs(6), &no_slide);
        assert_eq!(rot.frame_index["slow"], 1);
        let l = layout(&m, &rot, &metrics(500.0), &Fake);
        assert_eq!(l.items[0].frame.as_ref().unwrap().frame_index, 1);
    }

    /// A slot with two frames and a `key`, 6 s per frame.
    fn keyed(texts: [&str; 2], key: &str) -> Output {
        Output {
            rotate: Some(6),
            key: Some(key.into()),
            ..out(&texts)
        }
    }

    fn keyed_model(state: SlotState) -> StripModel {
        model(vec![single("s", state, None)])
    }

    /// `keyed` with key `a`, showing its second frame at the returned time.
    fn on_the_second_frame() -> (RotationState, Instant) {
        let m = keyed_model(SlotState::Ok(keyed(["title", "artist"], "a")));
        let mut rot = RotationState::default();
        let t0 = Instant::now();
        rot.tick(&m, t0, &no_slide);
        let t = t0 + Duration::from_secs(6);
        rot.tick(&m, t, &no_slide);
        assert_eq!(rot.frame_index["s"], 1);
        (rot, t)
    }

    #[test]
    fn a_new_key_starts_at_the_first_frame() {
        let (mut rot, t) = on_the_second_frame();
        let m = keyed_model(SlotState::Ok(keyed(["other", "artist"], "b")));
        rot.tick(&m, t + Duration::from_secs(4), &no_slide);
        assert_eq!(rot.frame_index["s"], 0);
        rot.tick(&m, t + Duration::from_secs(9), &no_slide);
        assert_eq!(rot.frame_index["s"], 0);
        rot.tick(&m, t + Duration::from_secs(10), &no_slide);
        assert_eq!(rot.frame_index["s"], 1);
    }

    #[test]
    fn the_same_key_keeps_the_frame() {
        let (mut rot, t) = on_the_second_frame();
        let m = keyed_model(SlotState::Ok(keyed(["other", "text"], "a")));
        rot.tick(&m, t + Duration::from_secs(1), &no_slide);
        assert_eq!(rot.frame_index["s"], 1);
    }

    #[test]
    fn a_new_key_counts_while_the_pointer_is_over_it() {
        let (mut rot, t) = on_the_second_frame();
        rot.paused_slot = Some("s".into());
        let m = keyed_model(SlotState::Ok(keyed(["other", "artist"], "b")));
        rot.tick(&m, t + Duration::from_secs(4), &no_slide);
        assert_eq!(rot.frame_index["s"], 0);
        rot.tick(&m, t + Duration::from_secs(9), &no_slide);
        assert_eq!(rot.frame_index["s"], 0);
    }

    #[test]
    fn a_failed_run_keeps_the_frame() {
        let (mut rot, t) = on_the_second_frame();
        let m = keyed_model(SlotState::Stale(keyed(["title", "artist"], "a")));
        rot.tick(&m, t + Duration::from_secs(1), &no_slide);
        assert_eq!(rot.frame_index["s"], 1);
    }

    #[test]
    fn a_new_key_after_a_single_frame_shows_the_first_frame_for_its_whole_time() {
        let (mut rot, t) = on_the_second_frame();
        let one = Output {
            key: Some("b".into()),
            ..out(&["no artist"])
        };
        rot.tick(
            &keyed_model(SlotState::Ok(one)),
            t + Duration::from_secs(1),
            &no_slide,
        );
        let m = keyed_model(SlotState::Ok(keyed(["other", "artist"], "c")));
        rot.tick(&m, t + Duration::from_secs(60), &no_slide);
        assert_eq!(rot.frame_index["s"], 0);
        rot.tick(&m, t + Duration::from_secs(65), &no_slide);
        assert_eq!(rot.frame_index["s"], 0);
    }

    #[test]
    fn a_second_frame_that_comes_later_waits_its_turn() {
        let (mut rot, t) = on_the_second_frame();
        let one = |key: &str| Output {
            key: Some(key.into()),
            ..out(&["title"])
        };
        let m = keyed_model(SlotState::Ok(one("b")));
        rot.tick(&m, t + Duration::from_secs(1), &no_slide);
        let m = keyed_model(SlotState::Ok(keyed(["title", "artist"], "b")));
        rot.tick(&m, t + Duration::from_secs(30), &no_slide);
        assert_eq!(rot.frame_index["s"], 0);
    }

    #[test]
    fn a_frame_waits_for_its_slide() {
        let m = keyed_model(SlotState::Ok(keyed(["long", "short"], "a")));
        let mut rot = RotationState::default();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let slide = |id: &str, f: &Frame| {
            assert_eq!(id, "s");
            let long = matches!(&f.blocks[0], Block::Text { value, .. } if value == "long");
            long.then(|| at(9))
        };
        rot.tick(&m, t0, &slide);
        assert_eq!(rot.next_due(&m, &slide), Some(at(9)));
        rot.tick(&m, at(8), &slide);
        assert_eq!(rot.frame_index["s"], 0);
        rot.tick(&m, at(9), &slide);
        assert_eq!(rot.frame_index["s"], 1);
        // The other frame keeps its normal time.
        assert_eq!(rot.next_due(&m, &slide), Some(at(15)));
    }

    #[test]
    fn a_group_does_not_wait_for_a_slide() {
        let ok = |t: &str| SlotState::Ok(out(&[t, "x"]));
        let g = group("g", 5, vec![member("a", ok("1")), member("b", ok("2"))]);
        let m = model(vec![g]);
        let mut rot = RotationState::default();
        let t0 = Instant::now();
        let slide = |_: &str, _: &Frame| Some(t0 + Duration::from_secs(60));
        rot.tick(&m, t0, &slide);
        let due = t0 + Duration::from_secs(5);
        assert_eq!(rot.next_due(&m, &slide), Some(due));
        rot.tick(&m, due, &slide);
        assert_eq!(rot.group_index["g"], 1);
    }

    #[test]
    fn next_due_is_the_earliest_rotation_across_keys() {
        // A 6 s two-frame clock next to an 8 s group.
        let clock = single("clock", SlotState::Ok(out(&["a", "b"])), None);
        let g = group(
            "g",
            8,
            vec![
                member("m1", SlotState::Ok(out(&["one"]))),
                member("m2", SlotState::Ok(out(&["two"]))),
            ],
        );
        let m = model(vec![clock, g]);
        let mut rot = RotationState::default();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        rot.tick(&m, t0, &no_slide);
        assert_eq!(rot.next_due(&m, &no_slide), Some(at(6)));
        rot.tick(&m, at(6), &no_slide);
        assert_eq!(rot.frame_index["clock"], 1);
        // The group is due at 8 s, not at the clock's next tick (12 s).
        assert_eq!(rot.next_due(&m, &no_slide), Some(at(8)));
        rot.tick(&m, at(8), &no_slide);
        assert_eq!(rot.group_index["g"], 1);
        assert_eq!(rot.next_due(&m, &no_slide), Some(at(12)));
    }

    #[test]
    fn next_due_is_none_when_nothing_rotates() {
        let m = model(vec![
            btc("s1"),
            group("solo", 5, vec![member("a", SlotState::Ok(out(&["x"])))]),
        ]);
        let mut rot = RotationState::default();
        rot.tick(&m, Instant::now(), &no_slide);
        assert_eq!(rot.next_due(&m, &no_slide), None);
    }

    #[test]
    fn frames_rotate_inside_the_shown_member() {
        let mut o = out(&["a", "b"]);
        o.rotate = Some(2);
        let g = group(
            "g",
            60,
            vec![
                member("m1", SlotState::Ok(o)),
                member("m2", SlotState::Ok(out(&["z"]))),
            ],
        );
        let m = model(vec![g]);
        let mut rot = RotationState::default();
        let t0 = Instant::now();
        rot.tick(&m, t0, &no_slide);
        rot.tick(&m, t0 + Duration::from_secs(2), &no_slide);
        let l = layout(&m, &rot, &metrics(500.0), &Fake);
        let f = l.items[0].frame.as_ref().unwrap();
        assert_eq!((f.instance_id.as_str(), f.frame_index), ("m1", 1));
    }

    #[test]
    fn a_member_that_comes_back_waits_for_the_turn_of_the_only_one_left() {
        let mut rot = RotationState::default();
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        rot.tick(&rota(&["a", "b"]), t0, &no_slide);
        rot.tick(&rota(&["a"]), at(1), &no_slide);
        let both = rota(&["a", "b"]);
        for (secs, shown) in [(100, "a"), (104, "a"), (105, "b")] {
            rot.tick(&both, at(secs), &no_slide);
            assert_eq!(shown_member(&both, &rot), shown, "after {secs} s");
        }
    }

    /// A group of 5 s with one frame per member.
    fn rota(ids: &[&str]) -> StripModel {
        let members = ids.iter().map(|id| member(id, SlotState::Ok(out(&["x"]))));
        model(vec![group("g", 5, members.collect())])
    }

    fn shown_member(m: &StripModel, rot: &RotationState) -> String {
        let l = layout(m, rot, &metrics(500.0), &Fake);
        l.items[0].frame.as_ref().unwrap().instance_id.clone()
    }

    #[test]
    fn a_group_keeps_its_shown_member_when_another_comes_or_goes() {
        let mut rot = RotationState::default();
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        rot.tick(&rota(&["a", "b", "c"]), t0, &no_slide);
        rot.tick(&rota(&["a", "b", "c"]), at(5), &no_slide);
        assert_eq!(shown_member(&rota(&["a", "b", "c"]), &rot), "b");
        for ids in [&["b", "c"][..], &["a", "b", "c"], &["a", "b"]] {
            rot.tick(&rota(ids), at(7), &no_slide);
            assert_eq!(shown_member(&rota(ids), &rot), "b", "{ids:?}");
        }
        // Its turn is as long as ever.
        rot.tick(&rota(&["a", "b"]), at(10), &no_slide);
        assert_eq!(shown_member(&rota(&["a", "b"]), &rot), "a");
        // Also after a step by hand.
        let all = rota(&["a", "b", "c"]);
        assert!(rot.advance("g", -1, &all));
        assert_eq!(shown_member(&all, &rot), "c");
        rot.tick(&rota(&["b", "c"]), at(11), &no_slide);
        assert_eq!(shown_member(&rota(&["b", "c"]), &rot), "c");
    }

    #[test]
    fn the_next_member_gets_a_full_turn_when_the_shown_one_goes() {
        let mut rot = RotationState::default();
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        rot.tick(&rota(&["a", "b", "c"]), t0, &no_slide);
        let left = rota(&["b", "c"]);
        for (secs, shown) in [(4, "b"), (8, "b"), (9, "c")] {
            rot.tick(&left, at(secs), &no_slide);
            assert_eq!(shown_member(&left, &rot), shown, "after {secs} s");
        }
    }

    #[test]
    fn indices_are_clamped_when_model_shrinks() {
        let mut rot = RotationState::default();
        rot.group_index.insert("g".into(), 5);
        rot.frame_index.insert("a".into(), 9);
        let g = group("g", 5, vec![member("a", SlotState::Ok(out(&["p", "q"])))]);
        let m = model(vec![g]);
        let l = layout(&m, &rot, &metrics(500.0), &Fake);
        let f = l.items[0].frame.as_ref().unwrap();
        assert_eq!(f.instance_id, "a");
        assert!(f.frame_index < 2);
        rot.tick(&m, Instant::now(), &no_slide);
        assert_eq!(rot.group_index["g"], 0);
        assert!(rot.frame_index["a"] < 2);
    }

    #[test]
    fn hit_test_finds_slot() {
        // s1 at [0, 85), s2 at [97, 182).
        let l = run(&model(vec![btc("s1"), btc("s2")]), 500.0);
        assert_eq!(hit_test(&l, 0.0), Some(Hit::Slot("s1".into())));
        assert_eq!(hit_test(&l, 84.9), Some(Hit::Slot("s1".into())));
        assert_eq!(hit_test(&l, 97.0), Some(Hit::Slot("s2".into())));
        assert_eq!(hit_test(&l, 181.0), Some(Hit::Slot("s2".into())));
    }

    #[test]
    fn hit_test_overflow_item() {
        // s1 at [0, 85), "+2" at [97, 119).
        let l = run(&model(vec![btc("s1"), btc("s2"), btc("s3")]), 150.0);
        assert_eq!(hit_test(&l, 97.0), Some(Hit::Overflow));
        assert_eq!(hit_test(&l, 118.0), Some(Hit::Overflow));
        assert_eq!(hit_test(&l, 119.0), None);
    }

    #[test]
    fn hit_test_gap_is_none() {
        let l = run(&model(vec![btc("s1"), btc("s2")]), 500.0);
        assert_eq!(hit_test(&l, 85.0), None);
        assert_eq!(hit_test(&l, 90.0), None);
        assert_eq!(hit_test(&l, -1.0), None);
        assert_eq!(hit_test(&l, 182.0), None);
        assert_eq!(hit_test(&StripLayout::default(), 0.0), None);
    }

    #[test]
    fn advance_moves_group_members_both_ways() {
        let g = group(
            "g",
            5,
            vec![
                member("a", SlotState::Ok(out(&["one"]))),
                member("b", SlotState::Ok(out(&["two"]))),
                member("c", SlotState::Ok(out(&["three"]))),
            ],
        );
        let m = model(vec![g]);
        let mut rot = RotationState::default();
        assert!(rot.advance("g", 1, &m));
        assert_eq!(rot.group_index["g"], 1);
        assert!(rot.advance("g", 1, &m));
        assert!(rot.advance("g", 1, &m));
        assert_eq!(rot.group_index["g"], 0);
        assert!(rot.advance("g", -1, &m));
        assert_eq!(rot.group_index["g"], 2);
    }

    #[test]
    fn advance_moves_frames_of_a_single_slot() {
        let m = model(vec![single("s", SlotState::Ok(out(&["a", "b"])), None)]);
        let mut rot = RotationState::default();
        assert!(rot.advance("s", -1, &m));
        assert_eq!(rot.frame_index["s"], 1);
        assert!(rot.advance("s", 1, &m));
        assert_eq!(rot.frame_index["s"], 0);
    }

    #[test]
    fn advance_does_nothing_without_alternatives() {
        let m = model(vec![
            btc("one-frame"),
            single("loading", SlotState::Loading, None),
            group("solo", 5, vec![member("a", SlotState::Ok(out(&["x"])))]),
        ]);
        let mut rot = RotationState::default();
        for id in ["one-frame", "loading", "solo", "missing"] {
            assert!(!rot.advance(id, 1, &m), "{id}");
        }
        assert!(!rot.advance("one-frame", 0, &m));
        assert!(rot.frame_index.is_empty());
    }

    #[test]
    fn tick_prunes_removed_slots() {
        let mut rot = RotationState::default();
        rot.group_index.insert("gone".into(), 1);
        rot.frame_index.insert("gone".into(), 1);
        rot.keys.insert("gone".into(), None);
        rot.tick(&model(vec![btc("s1")]), Instant::now(), &no_slide);
        assert!(rot.group_index.is_empty());
        assert!(rot.frame_index.is_empty());
        assert!(!rot.keys.contains_key("gone"));
    }

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn flyout_above_bottom_taskbar() {
        let work = rect(0, 0, 2560, 1552);
        let anchor = rect(2300, 1552, 2330, 1600);
        let g = flyout_geometry(&[100.0, 120.0], 40.0, 1.0, anchor, work, Edge::Bottom);
        assert_eq!(g.rect.bottom, anchor.top - px(FLYOUT_GAP_DIP, 1.0));
        assert_eq!(g.rect.right, anchor.right);
        // 8 + 40 + 4 + 40 + 8; 160 wide (the minimum).
        assert_eq!(g.rect.bottom - g.rect.top, 100);
        assert_eq!(g.rect.right - g.rect.left, 160);
        assert_eq!(g.rows, [rect(8, 8, 152, 48), rect(8, 52, 152, 92)]);
    }

    #[test]
    fn flyout_below_top_taskbar() {
        let work = rect(0, 48, 1920, 1080);
        let anchor = rect(1500, 0, 1530, 48);
        let g = flyout_geometry(&[100.0], 40.0, 1.5, anchor, work, Edge::Top);
        assert_eq!(g.rect.top, anchor.bottom + px(FLYOUT_GAP_DIP, 1.5));
        assert_eq!(g.rect.right, anchor.right);
        assert_eq!(g.rect.bottom - g.rect.top, px(8.0 + 40.0 + 8.0, 1.5));
    }

    #[test]
    fn flyout_clamped_to_work_area() {
        let work = rect(0, 0, 1920, 1032);
        let anchor = rect(10, 1032, 40, 1080);
        let g = flyout_geometry(&[200.0], 40.0, 1.0, anchor, work, Edge::Bottom);
        assert!(g.rect.left >= work.left);
        assert_eq!(g.rect.left, 0);
        assert_eq!(g.rect.right, 216);
        // A secondary monitor left of the primary one has negative x.
        let work = rect(-1920, 0, 0, 1040);
        let anchor = rect(-1915, 1040, -1890, 1080);
        let g = flyout_geometry(&[200.0], 40.0, 1.0, anchor, work, Edge::Bottom);
        assert_eq!((g.rect.left, g.rect.right), (-1920, -1704));
        assert_eq!(g.rect.bottom, 1040 - px(FLYOUT_GAP_DIP, 1.0));
        // Too tall for the space above: kept inside the top of the work area.
        let work = rect(0, 900, 1920, 1032);
        let g = flyout_geometry(
            &[200.0; 5],
            40.0,
            1.0,
            rect(500, 1032, 530, 1080),
            work,
            Edge::Bottom,
        );
        assert_eq!(g.rect.top, 900);
    }

    #[test]
    fn flyout_width_is_widest_row() {
        let work = rect(0, 0, 2560, 1552);
        let anchor = rect(2300, 1552, 2330, 1600);
        let g = flyout_geometry(&[80.0, 150.0], 40.0, 1.5, anchor, work, Edge::Bottom);
        assert_eq!(
            g.rect.right - g.rect.left,
            ((150.0_f32 + 16.0) * 1.5).round() as i32
        );
        // Rows span the inner width.
        assert!(g
            .rows
            .iter()
            .all(|r| r.left == px(8.0, 1.5) && r.right == px(158.0, 1.5)));
        // Narrow rows still get the 160 DIP minimum.
        let g = flyout_geometry(&[80.0, 140.0], 40.0, 1.5, anchor, work, Edge::Bottom);
        assert_eq!(g.rect.right - g.rect.left, px(160.0, 1.5));
    }

    #[test]
    fn flyout_caps_visible_rows() {
        let work = rect(0, 0, 2560, 1552);
        let anchor = rect(2300, 1552, 2330, 1600);
        let g = flyout_geometry(&[100.0; 20], 40.0, 1.0, anchor, work, Edge::Bottom);
        assert_eq!(g.rows.len(), FLYOUT_MAX_ROWS);
        assert_eq!(FLYOUT_MAX_ROWS, 12);
        assert_eq!(g.rect.bottom - g.rect.top, 16 + 12 * 40 + 11 * 4);
    }

    #[test]
    fn flyout_opens_sideways_from_a_vertical_taskbar() {
        let work = rect(72, 0, 2880, 1800);
        let anchor = rect(0, 1500, 72, 1536);
        let g = flyout_geometry(&[100.0], 40.0, 1.5, anchor, work, Edge::Left);
        // 160 x 56 DIPs, 8 from the taskbar.
        assert_eq!(g.rect, rect(84, 1452, 324, 1536));
        let work = rect(0, 0, 2808, 1800);
        let anchor = rect(2808, 3, 2880, 39);
        let g = flyout_geometry(&[100.0], 40.0, 1.5, anchor, work, Edge::Right);
        // Kept below the top of the screen.
        assert_eq!(g.rect, rect(2556, 0, 2796, 84));
    }

    #[test]
    fn taskbar_edge_of_a_vertical_taskbar() {
        let mon = rect(0, 0, 2880, 1800);
        assert_eq!(taskbar_edge(rect(0, 0, 72, 1800), mon), Edge::Left);
        assert_eq!(taskbar_edge(rect(2808, 0, 2880, 1800), mon), Edge::Right);
    }

    #[test]
    fn taskbar_edge_from_its_monitor() {
        let mon = rect(0, 0, 1920, 1080);
        assert_eq!(taskbar_edge(rect(0, 1032, 1920, 1080), mon), Edge::Bottom);
        assert_eq!(taskbar_edge(rect(0, 0, 1920, 48), mon), Edge::Top);
    }

    #[test]
    fn flyout_rows_are_the_hidden_slots_in_order() {
        let m = model(vec![btc("a"), btc("b"), btc("c")]);
        let rows = flyout_rows(
            &m,
            &RotationState::default(),
            &["c".into(), "b".into()],
            true,
            &Fake,
        );
        let ids: Vec<&str> = rows.iter().map(|p| p.slot_id.as_str()).collect();
        assert_eq!(ids, ["c", "b"]);
        assert_eq!(rows[0].width_dip, 11.0 * 7.0 + 2.0 * SLOT_PAD_DIP);
        assert_eq!(
            rows[0].frame.as_ref().map(|f| f.instance_id.as_str()),
            Some("c")
        );
    }
}
