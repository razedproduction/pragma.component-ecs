//! Components and their columns (DECISIONS #8, #27).

use std::collections::TryReserveError;
use std::mem;

/// Data attached to an entity.
///
/// Implemented for every `Send + Sync + 'static` type: any plain struct or enum is a component,
/// no derive is needed. An entity holds at most one component of each type.
///
/// ```
/// use pragma_ecs::{Component, World};
///
/// #[derive(Debug, PartialEq)]
/// struct Position { x: f32, y: f32 }
///
/// fn assert_component<T: Component>() {}
/// assert_component::<Position>();
///
/// let mut world = World::new();
/// let entity = world.spawn()?;
/// world.insert(entity, Position { x: 1.0, y: 2.0 })?;
/// assert_eq!(world.get::<Position>(entity), Some(&Position { x: 1.0, y: 2.0 }));
/// # Ok::<(), pragma_ecs::EcsError>(())
/// ```
pub trait Component: Send + Sync + 'static {}

impl<T: Send + Sync + 'static> Component for T {}

/// The rows of one component type in one table: the values and, parallel to them, their added
/// and changed ticks in two separate vectors, so that a write touches only the changed ticks
/// (DECISIONS #27). Internal; visible only because query machinery names it.
#[doc(hidden)]
#[derive(Debug)]
pub struct ColumnData<T> {
    values: Vec<T>,
    added: Vec<u64>,
    changed: Vec<u64>,
}

impl<T> Default for ColumnData<T> {
    fn default() -> Self {
        Self {
            values: Vec::new(),
            added: Vec::new(),
            changed: Vec::new(),
        }
    }
}

impl<T> ColumnData<T> {
    pub(crate) fn values(&self) -> &[T] {
        &self.values
    }

    /// The tick at which every row was added.
    pub(crate) fn added(&self) -> &[u64] {
        &self.added
    }

    /// The tick at which every row was last changed.
    pub(crate) fn changed(&self) -> &[u64] {
        &self.changed
    }

    /// The row count, if the values and both tick columns agree on it (a debug check).
    pub(crate) fn aligned_len(&self) -> Option<usize> {
        let rows = self.values.len();
        (self.added.len() == rows && self.changed.len() == rows).then_some(rows)
    }

    /// The values and their changed ticks at once, both mutably.
    pub(crate) fn parts_mut(&mut self) -> (&mut [T], &mut [u64]) {
        (&mut self.values, &mut self.changed)
    }

    /// The value of `row` and its changed tick.
    pub(crate) fn get_mut(&mut self, row: usize) -> Option<(&mut T, &mut u64)> {
        Some((self.values.get_mut(row)?, self.changed.get_mut(row)?))
    }

    /// Appends a row added at `added` and changed at `changed`. Callers reserve the room first
    /// ([`reserve_row`](Self::reserve_row)).
    pub(crate) fn push(&mut self, value: T, added: u64, changed: u64) {
        self.values.push(value);
        self.added.push(added);
        self.changed.push(changed);
    }

    /// Writes `value` at `row`: replaces the component there (changed at `tick`) and returns it
    /// or, if the column does not reach `row` yet, appends it (added and changed at `tick`;
    /// callers reserve the room first).
    pub(crate) fn put(&mut self, row: usize, value: T, tick: u64) -> Option<T> {
        match self.get_mut(row) {
            Some((slot, changed)) => {
                *changed = tick;
                Some(mem::replace(slot, value))
            }
            None => {
                debug_assert_eq!(
                    self.values.len(),
                    row,
                    "a new component goes to the next row"
                );
                self.push(value, tick, tick);
                None
            }
        }
    }

    /// Reserves room for one more row; returns how many rows fit without growing.
    pub(crate) fn reserve_row(&mut self) -> Result<usize, TryReserveError> {
        reserve_staggered(&mut self.values, 1)?;
        reserve_staggered(&mut self.added, 1)?;
        reserve_staggered(&mut self.changed, 1)?;
        let ticks = self.added.capacity().min(self.changed.capacity());
        Ok(self.values.capacity().min(ticks))
    }

    /// Moves `row` with its ticks to the end of `dest`; the last row takes its place. `false`
    /// (nothing changed) if `row` is out of range. Does not allocate if `dest` has room.
    pub(crate) fn move_row(&mut self, row: usize, dest: &mut Self) -> bool {
        match self.swap_remove(row) {
            Some((value, added, changed)) => {
                dest.push(value, added, changed);
                true
            }
            None => false,
        }
    }

    /// Removes `row` and returns its value and ticks (the last row takes its place).
    pub(crate) fn swap_remove(&mut self, row: usize) -> Option<(T, u64, u64)> {
        if row >= self.values.len() || row >= self.added.len() || row >= self.changed.len() {
            return None;
        }
        let added = self.added.swap_remove(row);
        let changed = self.changed.swap_remove(row);
        Some((self.values.swap_remove(row), added, changed))
    }
}

/// The page size whose multiples column blocks avoid (DECISIONS #42).
const PAGE: usize = 4096;

/// Where in a page a grown column block ends: half a page past a page multiple (DECISIONS #42).
const STAGGER: usize = PAGE / 2;

/// `Vec::try_reserve` with the same doubling, except that once a block reaches a page its byte
/// size is rounded up to `STAGGER` past a page multiple (DECISIONS #42).
///
/// With plain doubling every block of a column above a page is a page multiple, so blocks
/// reallocated back to back start a few bytes apart modulo 4096: a column read in a query can
/// then sit just below a column it writes, and each load of the next rows falsely waits on the
/// stores just made (4K aliasing). Odd half-page sizes spread the starts over the page.
#[inline]
fn reserve_staggered<U>(vec: &mut Vec<U>, additional: usize) -> Result<(), TryReserveError> {
    if vec.capacity().wrapping_sub(vec.len()) >= additional {
        return Ok(()); // also every zero-sized `U`: its capacity is `usize::MAX`
    }
    grow_staggered(vec, additional)
}

/// The growth path of [`reserve_staggered`], out of line like `Vec`'s.
#[cold]
#[inline(never)]
fn grow_staggered<U>(vec: &mut Vec<U>, additional: usize) -> Result<(), TryReserveError> {
    let size = size_of::<U>();
    let len = vec.len();
    let Some(needed) = len.checked_add(additional) else {
        return vec.try_reserve(additional); // the capacity overflow error
    };
    // The amortized growth of `Vec`, minimum capacity included.
    let min = match size {
        1 => 8,
        2..=1024 => 4,
        _ => 1,
    };
    let mut rows = needed.max(vec.capacity().saturating_mul(2)).max(min);
    let bytes = rows.saturating_mul(size);
    if bytes >= PAGE {
        let pad = (STAGGER.saturating_add(PAGE).saturating_sub(bytes % PAGE)) % PAGE;
        rows = rows.saturating_add(pad.div_ceil(size));
    }
    vec.try_reserve_exact(rows.saturating_sub(len))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_move_with_their_ticks() {
        let mut src = ColumnData::default();
        for (tick, value) in [(1, 1_u32), (2, 2), (3, 3)] {
            src.push(value, tick, tick * 10);
        }
        let mut dst = ColumnData::default();
        assert!(!src.move_row(3, &mut dst));
        assert!(src.move_row(0, &mut dst));
        assert_eq!(src.values(), [3, 2]);
        assert_eq!((src.added(), src.changed()), (&[3, 2][..], &[30, 20][..]));
        assert_eq!(dst.values(), [1]);
        assert_eq!((dst.added(), dst.changed()), (&[1][..], &[10][..]));

        assert_eq!(src.put(1, 7, 40), Some(2));
        assert_eq!((src.added(), src.changed()), (&[3, 2][..], &[30, 40][..]));
        assert!(src.reserve_row().unwrap() > 2);
        assert_eq!(src.put(2, 8, 50), None);
        assert_eq!(src.aligned_len(), Some(3));
    }

    #[test]
    fn grown_blocks_end_half_a_page_past_a_page_multiple() {
        let mut values: Vec<[f32; 3]> = Vec::new();
        let mut ticks: Vec<u64> = Vec::new();
        let mut grows = 0;
        for _ in 0..100_000 {
            let before = values.capacity();
            reserve_staggered(&mut values, 1).unwrap();
            reserve_staggered(&mut ticks, 1).unwrap();
            values.push([0.0; 3]);
            ticks.push(0);
            if values.capacity() != before {
                grows += 1;
                assert!(values.capacity() >= before * 2, "still doubling");
            }
            for bytes in [values.capacity() * 12, ticks.capacity() * 8] {
                assert!(bytes < PAGE || bytes % PAGE >= STAGGER, "{bytes} bytes");
                assert!(bytes < PAGE || bytes % PAGE < STAGGER + 12, "{bytes} bytes");
            }
        }
        assert!(grows < 20, "amortized: {grows} reallocations");

        let mut empty: Vec<()> = Vec::new();
        reserve_staggered(&mut empty, usize::MAX).unwrap();
        assert!(reserve_staggered(&mut ticks, usize::MAX).is_err());
        assert!(reserve_staggered(&mut ticks, usize::MAX / 4).is_err());
    }
}
