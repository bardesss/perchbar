//! Where the things that move by themselves are at a moment, and when that
//! next changes by a pixel, so the strip redraws only then.
//! No Win32 calls here; text measurement is injected through [`Measure`].

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::display::{Block, Frame};
use crate::strip::layout::{
    block_width, content_inset, lines, state_output, Measure, RotationState, BLOCK_GAP_DIP,
    COLUMN_PAD_DIP,
};
use crate::strip::model::{SlotKind, StripModel};

/// Redraws for motion never follow each other faster than this.
pub const MIN_STEP: Duration = Duration::from_millis(33);
/// How long text that is too long stands still before it slides.
pub const SLIDE_HOLD: Duration = Duration::from_secs(2);
/// How long it stands still at its end.
pub const SLIDE_END_HOLD: Duration = Duration::from_secs(1);
pub const SLIDE_DIP_PER_SEC: f32 = 30.0;
/// Slack added to a text box so rounding never triggers the ellipsis.
pub const TEXT_SLACK_DIP: f32 = 0.5;
/// Part of a pixel that floating point may be off.
const PIXEL_SLACK: f64 = 1e-6;

/// The value of a bar `elapsed` after its run.
pub fn bar_value(value: f64, per_second: f64, elapsed: Duration) -> f64 {
    (value + per_second * elapsed.as_secs_f64()).clamp(0.0, 1.0)
}

/// How much of a text does not fit in `room`; zero when it fits.
pub fn overflow(text_width: f32, room: f32) -> f32 {
    let over = text_width - room;
    if over > TEXT_SLACK_DIP {
        over
    } else {
        0.0
    }
}

/// Hold, slide and end hold together; zero when `overflow_dip` <= 0.
pub fn slide_total(overflow_dip: f32) -> Duration {
    if overflow_dip <= 0.0 {
        return Duration::ZERO;
    }
    SLIDE_HOLD + Duration::from_secs_f32(overflow_dip / SLIDE_DIP_PER_SEC) + SLIDE_END_HOLD
}

/// How far along the slide is, 0.0 to 1.0. `None` before and after it: at
/// rest at the start, with an ellipsis.
pub fn slide_progress(elapsed: Duration, overflow_dip: f32) -> Option<f32> {
    if elapsed >= slide_total(overflow_dip) {
        return None;
    }
    let sliding = elapsed.checked_sub(SLIDE_HOLD)?;
    Some((sliding.as_secs_f32() * SLIDE_DIP_PER_SEC / overflow_dip).min(1.0))
}

/// Time until a slide looks different; `None` when it is over. `overflow`
/// is in pixels, of which `speed` go by each second.
fn slide_wait(elapsed: Duration, total: Duration, overflow: f64, speed: f64) -> Option<Duration> {
    if elapsed >= total {
        return None;
    }
    let Some(sliding) = elapsed.checked_sub(SLIDE_HOLD) else {
        return Some(SLIDE_HOLD - elapsed);
    };
    let at = sliding.as_secs_f64() * speed;
    if at >= overflow {
        return Some(total - elapsed);
    }
    let next = ((at + PIXEL_SLACK).floor() + 1.0).min(overflow);
    Some(Duration::from_secs_f64((next - at) / speed))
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

/// The room for the blocks of a shown frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Room {
    /// Next to each other in this many DIPs.
    Row(f32),
    /// Below each other in a column this many DIPs wide.
    Column(f32),
}

/// A frame an instance shows: its index and the texts in it that may slide.
type Shown = (usize, Vec<String>);

/// Since when each instance shows its current text.
#[derive(Default)]
pub struct Motion {
    /// Off when Windows shows no animation effects: then nothing slides.
    pub enabled: bool,
    /// The room each instance on screen has. Without it, text only has to
    /// fit in its own width.
    pub rooms: HashMap<String, Room>,
    started: HashMap<String, (Shown, Instant)>,
}

impl Motion {
    pub fn new(enabled: bool) -> Motion {
        Motion {
            enabled,
            ..Motion::default()
        }
    }

    /// Call before every refresh. A shown frame with another index or other
    /// scrolling texts starts again; an instance that is not shown is forgotten.
    pub fn observe(&mut self, model: &StripModel, rot: &RotationState, now: Instant) {
        let mut before = std::mem::take(&mut self.started);
        for slot in &model.slots {
            let (id, state) = match &slot.kind {
                SlotKind::Single {
                    instance_id, state, ..
                } => (instance_id, state),
                SlotKind::Group { members, .. } => {
                    let index = rot.group_index.get(&slot.id).copied().unwrap_or(0);
                    let Some(m) = members.get(index % members.len().max(1)) else {
                        continue;
                    };
                    (&m.instance_id, &m.state)
                }
            };
            let Some(out) = state_output(state) else {
                continue;
            };
            let index = rot.frame_index.get(id).copied().unwrap_or(0) % out.frames.len();
            let texts: Vec<String> = out.frames[index]
                .blocks
                .iter()
                .flat_map(parts)
                .filter_map(|b| match b {
                    Block::Text {
                        value,
                        scroll: true,
                        ..
                    } => Some(value.clone()),
                    _ => None,
                })
                .collect();
            if texts.is_empty() {
                continue;
            }
            let shown = (index, texts);
            let start = match before.remove(id) {
                Some((last, start)) if last == shown => start,
                _ => now,
            };
            self.started.insert(id.clone(), (shown, start));
        }
    }

    /// The longest `slide_total` in the frame; zero when not `enabled`.
    pub fn frame_slide(&self, instance_id: &str, frame: &Frame, m: &dyn Measure) -> Duration {
        let mut longest = Duration::ZERO;
        self.each_slide(instance_id, frame, m, |over| {
            longest = longest.max(slide_total(over));
        });
        longest
    }

    /// When the text in the shown frame has slid past; `None` when nothing in
    /// it slides.
    pub fn slide_end(&self, instance_id: &str, frame: &Frame, m: &dyn Measure) -> Option<Instant> {
        let (_, start) = self.started.get(instance_id)?;
        let total = self.frame_slide(instance_id, frame, m);
        (total > Duration::ZERO).then(|| *start + total)
    }

    /// Starts the slide of an instance again: it was not on screen before.
    pub fn restart(&mut self, instance_id: &str, now: Instant) {
        if let Some((_, start)) = self.started.get_mut(instance_id) {
            *start = now;
        }
    }

    /// Calls `f` with the overflow of every text in the frame that does not
    /// fit and may slide.
    fn each_slide(
        &self,
        instance_id: &str,
        frame: &Frame,
        m: &dyn Measure,
        mut f: impl FnMut(f32),
    ) {
        let slides = |b: &Block| matches!(b, Block::Text { scroll: true, .. });
        if !self.enabled || !frame.blocks.iter().flat_map(parts).any(slides) {
            return;
        }
        self.each_drawn(instance_id, frame, m, |block, left| {
            if let Block::Text {
                value,
                size,
                width: Some(w),
                scroll: true,
                ..
            } = block
            {
                let over = overflow(m.text_width(value, *size), left.min(*w as f32));
                if over > 0.0 {
                    f(over);
                }
            }
        });
    }

    /// Calls `visit` with every block that is drawn, a stack as its two
    /// blocks, and the room from its left edge to where the slot ends.
    fn each_drawn(
        &self,
        instance_id: &str,
        frame: &Frame,
        m: &dyn Measure,
        mut visit: impl FnMut(&Block, f32),
    ) {
        match self.rooms.get(instance_id) {
            Some(Room::Column(width)) => {
                for line in lines(frame, *width, m) {
                    let inset = content_inset(&line.block, line.width, m);
                    let left = (width + line.width) / 2.0 - COLUMN_PAD_DIP - inset;
                    visit(&line.block, left);
                }
            }
            row => {
                let mut left = match row {
                    Some(Room::Row(width)) => *width,
                    _ => f32::INFINITY,
                };
                for block in &frame.blocks {
                    if left <= 0.0 {
                        break;
                    }
                    let width = block_width(block, m);
                    let inset = content_inset(block, width, m);
                    parts(block)
                        .into_iter()
                        .for_each(|b| visit(b, left - inset));
                    left -= width + BLOCK_GAP_DIP;
                }
            }
        }
    }
}

/// One block that moves by itself, in pixels.
enum Moving {
    Bar {
        value: f64,
        per_second: f64,
        width: f64,
    },
    /// Text that may slide `overflow_dip`.
    Slide {
        overflow_dip: f32,
        elapsed: Duration,
    },
}

impl Moving {
    /// Differs when the block looks different; -1 for text at rest.
    fn pixel(&self, scale: f32) -> i32 {
        match *self {
            Moving::Bar {
                value,
                per_second,
                width,
            } => bar_pixel(value, per_second, width),
            Moving::Slide {
                overflow_dip,
                elapsed,
            } => match slide_progress(elapsed, overflow_dip) {
                None => -1,
                Some(p) => bar_pixel(f64::from(p), 1.0, f64::from(overflow_dip * scale)),
            },
        }
    }

    fn wait(&self, scale: f32) -> Option<Duration> {
        match *self {
            Moving::Bar {
                value,
                per_second,
                width,
            } => bar_wait(value, per_second, width),
            Moving::Slide {
                overflow_dip,
                elapsed,
            } => slide_wait(
                elapsed,
                slide_total(overflow_dip),
                f64::from(overflow_dip * scale),
                f64::from(SLIDE_DIP_PER_SEC * scale),
            ),
        }
    }
}

/// Where everything that moves is at one moment.
pub struct Moment<'a> {
    now: Instant,
    ran_at: &'a HashMap<String, Instant>,
    motion: &'a Motion,
}

impl<'a> Moment<'a> {
    pub fn new(model: &'a StripModel, motion: &'a Motion, now: Instant) -> Moment<'a> {
        Moment {
            now,
            ran_at: &model.ran_at,
            motion,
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

    /// How far a text that is `overflow_dip` too long has slid, 0.0 to 1.0.
    /// `None` when it stands at its start, with an ellipsis.
    pub fn slide(&self, instance_id: &str, overflow_dip: f32) -> Option<f32> {
        slide_progress(self.sliding_for(instance_id)?, overflow_dip)
    }

    /// How long the instance shows its current text, if that may slide.
    fn sliding_for(&self, instance_id: &str) -> Option<Duration> {
        let (_, start) = self.motion.started.get(instance_id)?;
        let elapsed = self.now.saturating_duration_since(*start);
        self.motion.enabled.then_some(elapsed)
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
            .map(|b| b.pixel(scale))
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
            .filter_map(|b| b.wait(scale))
            .min()
            .map(|wait| wait.max(MIN_STEP))
    }

    fn moving(&self, instance_id: &str, frame: &Frame, scale: f32, m: &dyn Measure) -> Vec<Moving> {
        let mut found = Vec::new();
        let moves = |b: &Block| matches!(b, Block::Bar { per_second, .. } if *per_second != 0.0);
        if self.ran_at.contains_key(instance_id) && frame.blocks.iter().flat_map(parts).any(moves) {
            self.motion.each_drawn(instance_id, frame, m, |block, _| {
                if let Block::Bar {
                    value, per_second, ..
                } = block
                {
                    if *per_second != 0.0 {
                        found.push(Moving::Bar {
                            value: self.bar(instance_id, *value, *per_second),
                            per_second: *per_second,
                            width: f64::from(block_width(block, m)) * f64::from(scale),
                        });
                    }
                }
            });
        }
        if let Some(elapsed) = self.sliding_for(instance_id) {
            self.motion
                .each_slide(instance_id, frame, m, |overflow_dip| {
                    found.push(Moving::Slide {
                        overflow_dip,
                        elapsed,
                    });
                });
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
    use crate::display::{Color, Output, TextSize};
    use crate::strip::model::{Member, Slot, SlotKind, SlotState};

    /// A button narrower than its 24 DIPs has its text in the middle, so a
    /// slot that cuts it off leaves less room for the text.
    #[test]
    fn a_narrow_button_slides_in_the_room_it_is_drawn_in() {
        let frame = Frame {
            blocks: vec![Block::Text {
                value: "abcd".into(),
                color: Color::Default,
                size: TextSize::Normal,
                width: Some(20),
                scroll: true,
                action: Some("a".into()),
                label: Some("Do it".into()),
                disabled: false,
            }],
            tooltip: None,
            key: None,
        };
        let mut motion = Motion::new(true);
        for (room, over) in [(100.0, 20.0), (15.0, 27.0)] {
            motion.rooms.insert("w".into(), Room::Row(room));
            assert_eq!(motion.frame_slide("w", &frame, &Fake), slide_total(over));
        }
    }

    struct Fake;
    impl Measure for Fake {
        fn text_width(&self, text: &str, _size: TextSize) -> f32 {
            text.chars().count() as f32 * 10.0
        }
    }

    static STILL: std::sync::LazyLock<Motion> = std::sync::LazyLock::new(Motion::default);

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
        let moment = Moment::new(&model, &STILL, t);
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
            |f: &Frame, s: f64| Moment::new(&model, &STILL, t + secs(s)).pixels("a", f, 1.0, &Fake);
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
        let before = Moment::new(&model, &STILL, last);
        let wait = before.next_change("a", &f, scale, &Fake).unwrap();
        let after = Moment::new(&model, &STILL, last + wait + MIN_STEP * 10);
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
        let woken = Moment::new(&model, &STILL, t + secs(8.0 * 3600.0));
        assert_eq!(woken.bar("a", 0.2, 0.004), 1.0);
        assert_eq!(woken.next_change("a", &bar(0.2, 0.004), 1.0, &Fake), None);
    }

    #[test]
    fn a_bar_that_is_not_drawn_does_not_move() {
        let t = Instant::now();
        let model = ran(t);
        let mut motion = Motion::default();
        // 40 of text and a gap of 4, then the bar.
        let mut f = bar(0.0, 0.01);
        f.blocks.insert(0, sliding("four", 40).blocks.remove(0));
        let stacked = Frame {
            blocks: vec![
                f.blocks[0].clone(),
                Block::Stack {
                    top: Box::new(f.blocks[0].clone()),
                    bottom: Box::new(f.blocks[1].clone()),
                },
            ],
            ..f.clone()
        };
        for f in [&f, &stacked] {
            for (room, moves) in [(200.0, true), (45.0, true), (44.0, false), (20.0, false)] {
                motion.rooms.insert("a".into(), Room::Row(room));
                let moment = Moment::new(&model, &motion, t);
                let wait = moment.next_change("a", f, 1.0, &Fake);
                assert_eq!(wait.is_some(), moves, "{room}");
                assert_eq!(moment.pixels("a", f, 1.0, &Fake).len(), usize::from(moves));
            }
        }
    }

    /// A column 48 wide draws a bar of 100 in 44.
    #[test]
    fn a_bar_in_a_column_waits_for_a_pixel_of_its_own_width() {
        let t = Instant::now();
        let model = ran(t);
        let mut motion = Motion::default();
        motion.rooms.insert("a".into(), Room::Column(48.0));
        let moment = Moment::new(&model, &motion, t);
        let wait = moment.next_change("a", &bar(0.0, 0.01), 1.0, &Fake);
        assert!(close(wait.unwrap().as_secs_f64(), 100.0 / 44.0), "{wait:?}");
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
        let moment = Moment::new(&model, &STILL, t);
        assert_eq!(moment.next_change("a", &f, 1.0, &Fake), Some(secs(1.0)));
        assert_eq!(moment.pixels("a", &f, 1.0, &Fake).len(), 1);
    }

    /// `value` as sliding text `width` wide.
    fn sliding(value: &str, width: u32) -> Frame {
        Frame {
            blocks: vec![Block::Text {
                value: value.into(),
                color: Color::Default,
                size: TextSize::Normal,
                width: Some(width),
                scroll: true,
                action: None,
                label: None,
                disabled: false,
            }],
            tooltip: None,
            key: None,
        }
    }

    fn state(frames: Vec<Frame>) -> SlotState {
        SlotState::Ok(Output {
            frames,
            rotate: None,
            key: None,
            hide: None,
        })
    }

    fn single(frames: Vec<Frame>) -> StripModel {
        StripModel {
            slots: vec![Slot {
                id: "a".into(),
                kind: SlotKind::Single {
                    instance_id: "a".into(),
                    widget_dir: Default::default(),
                    state: state(frames),
                    max_width: None,
                },
            }],
            ..StripModel::default()
        }
    }

    #[test]
    fn a_slide_holds_moves_and_holds() {
        assert_eq!(slide_total(60.0), secs(5.0));
        assert_eq!(slide_total(0.0), Duration::ZERO);
        assert_eq!(slide_total(-5.0), Duration::ZERO);
        let at = |s| slide_progress(secs(s), 60.0);
        assert_eq!(at(1.9), None);
        assert_eq!(at(3.0), Some(0.5));
        assert_eq!(at(4.5), Some(1.0));
        assert_eq!(at(5.1), None);
        assert_eq!(slide_progress(secs(3.0), 0.0), None);
    }

    #[test]
    fn the_same_text_does_not_slide_again() {
        let mut motion = Motion::new(true);
        let mut rot = RotationState::default();
        let t = Instant::now();
        let long = || sliding("ten chars.", 40);
        let model = single(vec![long(), long()]);
        // Half way at 3 s after its start.
        let half = |motion: &Motion, s: f64| {
            Moment::new(&model, motion, t + secs(s)).slide("a", 60.0) == Some(0.5)
        };
        motion.observe(&model, &rot, t);
        assert!(half(&motion, 3.0));
        motion.observe(&model.clone(), &rot, t + secs(2.0));
        assert!(half(&motion, 3.0));
        // Other text starts again.
        let other = single(vec![sliding("other text", 40), long()]);
        motion.observe(&other, &rot, t + secs(4.0));
        assert!(half(&motion, 7.0));
        // So does another frame with the same text.
        motion.observe(&model, &rot, t + secs(8.0));
        rot.frame_index.insert("a".into(), 1);
        motion.observe(&model, &rot, t + secs(9.0));
        assert!(half(&motion, 12.0));
        // An instance that is gone is forgotten.
        motion.observe(&StripModel::default(), &rot, t + secs(10.0));
        assert!(!half(&motion, 12.0));
    }

    #[test]
    fn a_group_member_that_comes_back_slides_again() {
        let member = |id: &str| Member {
            instance_id: id.into(),
            widget_dir: Default::default(),
            state: state(vec![sliding("ten chars.", 40)]),
        };
        let model = StripModel {
            slots: vec![Slot {
                id: "g".into(),
                kind: SlotKind::Group {
                    interval: 5,
                    members: vec![member("a"), member("b")],
                },
            }],
            ..StripModel::default()
        };
        let mut motion = Motion::new(true);
        let mut rot = RotationState::default();
        let t = Instant::now();
        motion.observe(&model, &rot, t);
        rot.group_index.insert("g".into(), 1);
        motion.observe(&model, &rot, t + secs(5.0));
        let slide =
            |motion: &Motion, id: &str, s| Moment::new(&model, motion, t + secs(s)).slide(id, 60.0);
        assert_eq!(slide(&motion, "a", 3.0), None);
        assert_eq!(slide(&motion, "b", 8.0), Some(0.5));
        rot.group_index.insert("g".into(), 0);
        motion.observe(&model, &rot, t + secs(10.0));
        assert_eq!(slide(&motion, "a", 13.0), Some(0.5));
    }

    #[test]
    fn off_means_no_slide() {
        let mut motion = Motion::default();
        let t = Instant::now();
        let f = sliding("ten chars.", 40);
        let model = single(vec![f.clone()]);
        motion.observe(&model, &RotationState::default(), t);
        let moment = Moment::new(&model, &motion, t + secs(3.0));
        assert_eq!(moment.slide("a", 60.0), None);
        assert_eq!(motion.frame_slide("a", &f, &Fake), Duration::ZERO);
        assert!(moment.pixels("a", &f, 1.0, &Fake).is_empty());
        assert_eq!(moment.next_change("a", &f, 1.0, &Fake), None);
        motion.enabled = true;
        assert_eq!(motion.frame_slide("a", &f, &Fake), secs(5.0));
    }

    #[test]
    fn a_slide_waits_for_its_next_pixel() {
        let mut motion = Motion::new(true);
        let t = Instant::now();
        // 100 wide in 40: slides 60 in 2 s.
        let f = sliding("ten chars.", 40);
        let model = single(vec![f.clone()]);
        motion.observe(&model, &RotationState::default(), t);
        let at = |s: f64| {
            let moment = Moment::new(&model, &motion, t + secs(s));
            (
                moment.pixels("a", &f, 1.0, &Fake)[0],
                moment.next_change("a", &f, 1.0, &Fake),
            )
        };
        assert_eq!(at(0.5), (-1, Some(secs(1.5))));
        assert_eq!(at(2.0).0, 0);
        let (pixel, wait) = at(3.0);
        assert_eq!(pixel, 30);
        let wait = wait.unwrap();
        assert!(wait >= MIN_STEP && wait < MIN_STEP * 2, "{wait:?}");
        assert_eq!(at(4.5), (60, Some(secs(0.5))));
        assert_eq!(at(5.0), (-1, None));
        // Text that fits never moves.
        let f = sliding("four", 40);
        let moment = Moment::new(&model, &motion, t + secs(3.0));
        assert!(moment.pixels("a", &f, 1.0, &Fake).is_empty());
        assert_eq!(motion.frame_slide("a", &f, &Fake), Duration::ZERO);
    }

    #[test]
    fn a_slide_is_timed_for_the_room_there_is() {
        let mut motion = Motion::new(true);
        // Fits its own width of 100, but not a slot with 40 of room.
        let mut f = sliding("ten chars.", 100);
        assert_eq!(motion.frame_slide("a", &f, &Fake), Duration::ZERO);
        motion.rooms.insert("a".into(), Room::Row(40.0));
        assert_eq!(motion.frame_slide("a", &f, &Fake), slide_total(60.0));
        // A column 48 wide has 44 for text.
        motion.rooms.insert("a".into(), Room::Column(48.0));
        assert_eq!(motion.frame_slide("a", &f, &Fake), slide_total(56.0));
        // What stands before it takes room too: 16 and a gap of 4.
        let ring = Block::Ring {
            value: 0.5,
            color: Color::Default,
        };
        f.blocks.insert(0, ring);
        motion.rooms.insert("a".into(), Room::Row(60.0));
        assert_eq!(motion.frame_slide("a", &f, &Fake), slide_total(60.0));
        // Nothing of it shows.
        motion.rooms.insert("a".into(), Room::Row(20.0));
        assert_eq!(motion.frame_slide("a", &f, &Fake), Duration::ZERO);
    }
}
