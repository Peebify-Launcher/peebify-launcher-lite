// ------------ Drag Reorder ------------
// The rules of reordering a vertical list (the sidebar's games and the Settings library list): a press that moves
// 4 px picks the row up, the slot it would land in, how far the others step aside, where it settles, and Alt+arrows.

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_UP};

use peebify_ui::event::Key;

pub const DRAG_THRESHOLD: f32 = 4.0;
pub const SETTLE_MS: u32 = 170;
pub const SHIFT_MS: u32 = 180;
pub const SWAP_MS: u32 = 260;
pub const LIFT_SCALE: f32 = 1.02;
pub const KEY_HINT: &str = "games.reorderHint";

// ------------ Slots And The Held Row ------------
// Each row's top and bottom when the drag began, the step between two rows, and the held row's state: where it came
// from, the slot it would land in, how far it is pulled and whether it is dragged, settling or landing.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slot {
    pub top: f32,
    pub bottom: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Drag,
    Settle,
    Land,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Held {
    pub from: usize,
    pub to: usize,
    pub offset: f32,
    pub step: f32,
    pub phase: Phase,
}

// Tells whether a press has moved far enough to pick the row up.
pub fn crossed(start_y: f32, y: f32) -> bool {
    (y - start_y).abs() >= DRAG_THRESHOLD
}

// Returns the distance between a row and the next one, or the one before for the last row.
pub fn step_of(slots: &[Slot], from: usize) -> f32 {
    match (slots.get(from), slots.get(from + 1), from.checked_sub(1).and_then(|before| slots.get(before))) {
        (Some(here), Some(next), _) => next.top - here.top,
        (Some(here), None, Some(before)) => here.top - before.top,
        _ => 0.0,
    }
}

// Keeps the held row inside the list and returns its offset with the nearest slot it would land in.
pub fn aim(slots: &[Slot], from: usize, step: f32, pulled: f32) -> Option<(f32, usize)> {
    let (first, last, here) = (slots.first()?, slots.last()?, slots.get(from)?);
    let offset = pulled.max(first.top - here.top).min(last.bottom - here.bottom);
    let stepped = if step > 0.0 { (offset / step).round() as isize } else { 0 };
    let to = (from as isize + stepped).clamp(0, slots.len() as isize - 1) as usize;
    Some((offset, to))
}

// Returns how far a row steps aside while another is held, one step toward the gap or none.
pub fn shift_for(held: &Held, index: usize) -> f32 {
    if held.to > held.from && index > held.from && index <= held.to {
        -held.step
    } else if held.to < held.from && index >= held.to && index < held.from {
        held.step
    } else {
        0.0
    }
}

// Returns where a dropped row settles relative to its start, measured by the edge it moved toward.
pub fn rest_offset(slots: &[Slot], from: usize, to: usize) -> f32 {
    let (Some(start), Some(end)) = (slots.get(from), slots.get(to)) else {
        return 0.0;
    };
    match to.cmp(&from) {
        std::cmp::Ordering::Equal => 0.0,
        std::cmp::Ordering::Greater => end.bottom - start.bottom,
        std::cmp::Ordering::Less => end.top - start.top,
    }
}

// Returns the list with the held row moved to its new slot, or none when it stays or is out of range.
pub fn preview_order<T: Clone>(ids: &[T], from: usize, to: usize) -> Option<Vec<T>> {
    if from == to || from >= ids.len() || to >= ids.len() {
        return None;
    }
    let mut order = ids.to_vec();
    let moved = order.remove(from);
    order.insert(to, moved);
    Some(order)
}

// ------------ Keyboard ------------
// Alt with Up or Down moves the focused row one slot, and nothing else held; a move past either end is refused.

// Returns the slot Alt with Up or Down moves the row to, or none for other keys or a move past either end.
pub fn key_target(key: &Key, index: usize, count: usize) -> Option<usize> {
    let mods = key.mods;
    if !key.down || !mods.alt || mods.ctrl || mods.shift || mods.win {
        return None;
    }
    let to = match key.vk {
        VK_UP => index.checked_sub(1)?,
        VK_DOWN => index + 1,
        _ => return None,
    };
    (to < count).then_some(to)
}

// ------------ Tests ------------
// The threshold, the clamped and rounded landing slot, how far the others step aside, where the held row settles,
// the preview order and the keys, as useReorder.ts does them.

#[cfg(test)]
mod tests {
    use peebify_ui::event::Mods;

    use super::*;

    fn rows(count: usize) -> Vec<Slot> {
        (0..count).map(|index| Slot { top: index as f32 * 46.0, bottom: index as f32 * 46.0 + 40.0 }).collect()
    }

    #[test]
    fn a_press_becomes_a_drag_only_past_four_pixels() {
        assert!(!crossed(100.0, 103.9));
        assert!(!crossed(100.0, 96.1));
        assert!(crossed(100.0, 104.0) && crossed(100.0, 96.0));
    }

    #[test]
    fn the_step_is_the_next_rows_distance_or_the_previous_ones_at_the_end() {
        let slots = rows(4);
        assert_eq!(step_of(&slots, 0), 46.0);
        assert_eq!(step_of(&slots, 3), 46.0);
        assert_eq!(step_of(&slots[..1], 0), 0.0);
        assert_eq!(step_of(&slots, 9), 0.0);
    }

    #[test]
    fn the_held_row_is_kept_inside_the_list_and_lands_on_the_nearest_slot() {
        let slots = rows(4);
        assert_eq!(aim(&slots, 1, 46.0, 30.0), Some((30.0, 2)));
        assert_eq!(aim(&slots, 1, 46.0, 22.0), Some((22.0, 1)));
        assert_eq!(aim(&slots, 1, 46.0, -500.0), Some((-46.0, 0)));
        assert_eq!(aim(&slots, 1, 46.0, 500.0), Some((92.0, 3)));
        assert_eq!(aim(&slots, 0, 0.0, 30.0), Some((30.0, 0)));
        assert_eq!(aim(&[], 0, 46.0, 30.0), None);
    }

    #[test]
    fn the_rows_between_step_aside_by_one_slot_toward_the_gap() {
        let down = Held { from: 1, to: 3, offset: 92.0, step: 46.0, phase: Phase::Drag };
        assert_eq!([0, 1, 2, 3].map(|index| shift_for(&down, index)), [0.0, 0.0, -46.0, -46.0]);
        let up = Held { from: 3, to: 1, ..down };
        assert_eq!([0, 1, 2, 3].map(|index| shift_for(&up, index)), [0.0, 46.0, 46.0, 0.0]);
        let still = Held { to: 1, ..down };
        assert!((0..4).all(|index| shift_for(&still, index) == 0.0));
    }

    #[test]
    fn a_dropped_row_settles_by_the_edge_it_moved_toward() {
        let slots = rows(4);
        assert_eq!(rest_offset(&slots, 1, 3), 92.0);
        assert_eq!(rest_offset(&slots, 3, 0), -138.0);
        assert_eq!(rest_offset(&slots, 2, 2), 0.0);
        assert_eq!(rest_offset(&slots, 2, 7), 0.0);
    }

    #[test]
    fn the_preview_moves_the_held_row_and_none_when_it_stays() {
        assert_eq!(preview_order(&["a", "b", "c", "d"], 0, 2), Some(vec!["b", "c", "a", "d"]));
        assert_eq!(preview_order(&["a", "b", "c", "d"], 3, 1), Some(vec!["a", "d", "b", "c"]));
        assert_eq!(preview_order(&["a", "b"], 1, 1), None);
        assert_eq!(preview_order(&["a", "b"], 1, 2), None);
    }

    #[test]
    fn alt_with_an_arrow_moves_one_slot_and_nothing_else_does() {
        let alt = Mods { alt: true, ..Mods::default() };
        let key = |vk: u16, mods: Mods| Key { vk, down: true, mods, ..Key::default() };
        assert_eq!(key_target(&key(VK_UP, alt), 2, 4), Some(1));
        assert_eq!(key_target(&key(VK_DOWN, alt), 2, 4), Some(3));
        assert_eq!(key_target(&key(VK_UP, alt), 0, 4), None);
        assert_eq!(key_target(&key(VK_DOWN, alt), 3, 4), None);
        assert_eq!(key_target(&key(VK_UP, Mods::default()), 2, 4), None);
        assert_eq!(key_target(&key(VK_UP, Mods { shift: true, ..alt }), 2, 4), None);
        assert_eq!(key_target(&Key { down: false, ..key(VK_UP, alt) }, 2, 4), None);
        assert_eq!(key_target(&key(0x41, alt), 2, 4), None);
        assert_eq!(KEY_HINT, "games.reorderHint");
    }
}
