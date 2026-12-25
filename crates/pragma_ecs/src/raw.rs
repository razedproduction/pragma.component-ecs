//! The `unsafe` storage of the crate (DECISIONS #46): every other file forbids `unsafe`.
//!
//! Two types with a safe interface, whose fields nothing outside this file can reach:
//!
//! - [`ColumnData<T>`]: one component column. The values and their two tick columns share one
//!   length and one capacity, so appending, moving and removing a row check each once instead of
//!   once per array. The memory is still allocated, grown and freed by `Vec`: a [`Buffer`] is a
//!   `Vec` without its length, turned back into one for everything that is not a plain row access.
//! - [`AnyStore`]: a boxed store of any component type with its `TypeId` next to the box, so that
//!   a checked downcast is one comparison instead of a virtual call.

use std::alloc::{Layout, handle_alloc_error};
use std::any::TypeId;
use std::collections::TryReserveError;
use std::fmt;
use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::ptr::{self, NonNull};
use std::slice;

use crate::component::{Component, reserve_staggered};
use crate::store::{Columns, Store};

/// The memory of a `Vec<U>` whose length is kept elsewhere: the pointer and the capacity of a
/// `Vec` that was taken apart. Dropping it frees nothing; its owner does with
/// [`take_vec`](Self::take_vec).
struct Buffer<U> {
    ptr: NonNull<U>,
    cap: usize,
}

impl<U> Buffer<U> {
    const EMPTY: Self = Self {
        ptr: NonNull::dangling(),
        cap: 0,
    };

    /// Takes `vec` apart; its length is up to the caller.
    fn new(vec: Vec<U>) -> Self {
        let mut vec = ManuallyDrop::new(vec);
        // SAFETY: the pointer of a `Vec` is never null: the standard library guarantees it, also
        // for one that has not allocated.
        let ptr = unsafe { NonNull::new_unchecked(vec.as_mut_ptr()) };
        Self {
            ptr,
            cap: vec.capacity(),
        }
    }

    /// The `Vec` back, leaving an empty buffer.
    ///
    /// # Safety
    ///
    /// The first `len` elements must be initialized, and are owned by the `Vec` from now on.
    unsafe fn take_vec(&mut self, len: usize) -> Vec<U> {
        let Self { ptr, cap } = std::mem::replace(self, Self::EMPTY);
        // SAFETY: `ptr` and `cap` are those of a `Vec<U>` (`new`), or of an empty one (`EMPTY`),
        // and are used once: the buffer no longer has them. The caller vouches for `len`, which
        // is at most `cap` because that many elements are in the buffer.
        unsafe { Vec::from_raw_parts(ptr.as_ptr(), len, cap) }
    }
}

/// The rows of one component type in one table: the values and, parallel to them, their added
/// and changed ticks in two separate arrays, so that a write touches only the changed ticks
/// (DECISIONS #27). Internal; visible only because query machinery names it.
///
/// Invariants, kept by every method:
///
/// 1. the first `len` elements of each of the three buffers are initialized and owned by the
///    column, the others are not initialized;
/// 2. `len <= room`, and `room` is at most the capacity of each buffer.
#[doc(hidden)]
pub struct ColumnData<T> {
    values: Buffer<T>,
    added: Buffer<u64>,
    changed: Buffer<u64>,
    len: usize,
    room: usize,
    /// The column owns values of `T`.
    marker: PhantomData<T>,
}

// SAFETY: a column owns its buffers like the three `Vec`s they came from, `Vec<T>` and
// `Vec<u64>`, and gives out references to their elements only through borrows of itself. `Vec<T>`
// is `Send` if `T` is.
unsafe impl<T: Send> Send for ColumnData<T> {}

// SAFETY: as for `Send`; `&ColumnData<T>` gives out only `&T` and `&u64`, and `Vec<T>` is `Sync`
// if `T` is.
unsafe impl<T: Sync> Sync for ColumnData<T> {}

impl<T> Default for ColumnData<T> {
    fn default() -> Self {
        Self {
            values: Buffer::EMPTY,
            added: Buffer::EMPTY,
            changed: Buffer::EMPTY,
            len: 0,
            room: 0,
            marker: PhantomData,
        }
    }
}

impl<T> fmt::Debug for ColumnData<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ColumnData")
            .field("rows", &self.len)
            .finish_non_exhaustive()
    }
}

impl<T> Drop for ColumnData<T> {
    fn drop(&mut self) {
        let len = std::mem::take(&mut self.len);
        self.room = 0;
        // SAFETY: invariant 1; the column is left without rows, so nothing uses them again.
        // All three are `Vec`s before the first value is dropped: a panic frees them all.
        let _columns = unsafe {
            (
                self.values.take_vec(len),
                self.added.take_vec(len),
                self.changed.take_vec(len),
            )
        };
    }
}

impl<T> ColumnData<T> {
    /// Number of rows.
    #[inline(always)]
    pub(crate) const fn len(&self) -> usize {
        self.len
    }

    #[inline(always)]
    pub(crate) const fn values(&self) -> &[T] {
        // SAFETY: invariant 1; the slice borrows the column, which stays unchanged meanwhile.
        unsafe { slice::from_raw_parts(self.values.ptr.as_ptr(), self.len) }
    }

    /// The tick at which every row was added.
    #[inline(always)]
    pub(crate) const fn added(&self) -> &[u64] {
        // SAFETY: as in `values`.
        unsafe { slice::from_raw_parts(self.added.ptr.as_ptr(), self.len) }
    }

    /// The tick at which every row was last changed.
    #[inline(always)]
    pub(crate) const fn changed(&self) -> &[u64] {
        // SAFETY: as in `values`.
        unsafe { slice::from_raw_parts(self.changed.ptr.as_ptr(), self.len) }
    }

    /// The values and their changed ticks at once, both mutably: slices of the same length.
    #[inline(always)]
    pub(crate) const fn parts_mut(&mut self) -> (&mut [T], &mut [u64]) {
        // SAFETY: invariant 1; the slices borrow the column exclusively and lie in two different
        // buffers, so they do not overlap.
        unsafe {
            (
                slice::from_raw_parts_mut(self.values.ptr.as_ptr(), self.len),
                slice::from_raw_parts_mut(self.changed.ptr.as_ptr(), self.len),
            )
        }
    }

    /// The value of `row` and its changed tick.
    #[inline(always)]
    pub(crate) fn get_mut(&mut self, row: usize) -> Option<(&mut T, &mut u64)> {
        // Of the two bounds checks one is compiled: the slices have the same length.
        let (values, ticks) = self.parts_mut();
        Some((values.get_mut(row)?, ticks.get_mut(row)?))
    }

    /// Reserves room for one more row; returns how many rows fit without growing.
    #[inline]
    pub(crate) fn reserve_row(&mut self) -> Result<usize, TryReserveError> {
        if self.len >= self.room {
            self.grow()?;
        }
        Ok(self.room)
    }

    /// Makes `room` larger than `len`; on an error the rows are unchanged.
    #[cold]
    #[inline(never)]
    fn grow(&mut self) -> Result<(), TryReserveError> {
        /// Grows one buffer of `len` elements if it is full; returns its capacity.
        ///
        /// # Safety
        ///
        /// The first `len` elements must be initialized.
        unsafe fn grow<U>(buffer: &mut Buffer<U>, len: usize) -> Result<usize, TryReserveError> {
            // SAFETY: the caller's promise; the elements return to the buffer below, whether or
            // not the `Vec` grew, and nothing in between panics.
            let mut vec = unsafe { buffer.take_vec(len) };
            let result = reserve_staggered(&mut vec, 1);
            *buffer = Buffer::new(vec);
            result.map(|()| buffer.cap)
        }
        // SAFETY: invariant 1. `room` stays valid if a later buffer fails: capacities only grow.
        let (values, added, changed) = unsafe {
            (
                grow(&mut self.values, self.len)?,
                grow(&mut self.added, self.len)?,
                grow(&mut self.changed, self.len)?,
            )
        };
        self.room = values.min(added).min(changed);
        Ok(())
    }

    /// Room for one more row, for callers that reserved it before: like `Vec::push`, does not
    /// return if there is none and it cannot be allocated.
    #[inline(always)]
    fn ensure_room(&mut self) {
        if self.reserve_row().is_err() {
            handle_alloc_error(Layout::new::<T>());
        }
    }

    /// Appends a row added at `added` and changed at `changed`. Callers reserve the room first
    /// ([`reserve_row`](Self::reserve_row)).
    #[inline]
    pub(crate) fn push(&mut self, value: T, added: u64, changed: u64) {
        self.ensure_room();
        // SAFETY: `len < room`, so the element `len` of each buffer is in bounds and not
        // initialized (invariants 1 and 2): writing it drops nothing. Then all `len + 1` are.
        unsafe {
            self.values.ptr.as_ptr().add(self.len).write(value);
            self.added.ptr.as_ptr().add(self.len).write(added);
            self.changed.ptr.as_ptr().add(self.len).write(changed);
        }
        self.len = self.len.wrapping_add(1); // at most `room`
    }

    /// Moves `row` with its ticks to the end of `dest`; the last row takes its place. `false`
    /// (nothing changed) if `row` is out of range. Does not allocate if `dest` has room.
    #[inline]
    pub(crate) fn move_row(&mut self, row: usize, dest: &mut Self) -> bool {
        /// Copies element `row` of `from` to `end` of `to` and `last` of `from` over it.
        ///
        /// # Safety
        ///
        /// `row` and `last` must be in bounds of `from` and initialized, `end` in bounds of `to`,
        /// which is another buffer.
        #[inline(always)]
        unsafe fn take<U>(from: &Buffer<U>, row: usize, last: usize, to: &Buffer<U>, end: usize) {
            // SAFETY: the caller's promise; `row` may be `last`, which `ptr::copy` allows.
            unsafe {
                let source = from.ptr.as_ptr();
                ptr::copy_nonoverlapping(source.add(row), to.ptr.as_ptr().add(end), 1);
                ptr::copy(source.add(last), source.add(row), 1);
            }
        }
        if row >= self.len {
            return false;
        }
        dest.ensure_room();
        let (last, end) = (self.len.wrapping_sub(1), dest.len);
        // SAFETY: `row <= last < self.len` are initialized, and `end < dest.room` is in bounds
        // and not initialized (invariants 1 and 2). `self` and `dest` are exclusive borrows of
        // two columns. The value of `row` is now owned by `dest` and the one of `last` by `row`,
        // so the lengths change below without a drop; nothing in between panics.
        unsafe {
            take(&self.values, row, last, &dest.values, end);
            take(&self.added, row, last, &dest.added, end);
            take(&self.changed, row, last, &dest.changed, end);
        }
        self.len = last;
        dest.len = end.wrapping_add(1);
        true
    }

    /// Writes `value` at `row`: replaces the component there (changed at `tick`) and returns it
    /// or, if the column does not reach `row` yet, appends it (added and changed at `tick`;
    /// callers reserve the room first).
    #[inline]
    pub(crate) fn put(&mut self, row: usize, value: T, tick: u64) -> Option<T> {
        match self.get_mut(row) {
            Some((slot, changed)) => {
                *changed = tick;
                Some(std::mem::replace(slot, value))
            }
            None => {
                debug_assert_eq!(self.len, row, "a new component goes to the next row");
                self.push(value, tick, tick);
                None
            }
        }
    }

    /// Removes `row` and returns its value and ticks (the last row takes its place).
    #[inline]
    pub(crate) fn swap_remove(&mut self, row: usize) -> Option<(T, u64, u64)> {
        /// Reads element `row` and copies `last` over it.
        ///
        /// # Safety
        ///
        /// Both must be in bounds and initialized; `last` is not to be used again.
        #[inline(always)]
        unsafe fn take<U>(from: &Buffer<U>, row: usize, last: usize) -> U {
            // SAFETY: the caller's promise; `row` may be `last`, which `ptr::copy` allows.
            unsafe {
                let element = from.ptr.as_ptr().add(row);
                let value = element.read();
                ptr::copy(from.ptr.as_ptr().add(last), element, 1);
                value
            }
        }
        if row >= self.len {
            return None;
        }
        self.len = self.len.wrapping_sub(1);
        // SAFETY: `row` is at most the old last row, now `len`; both were initialized
        // (invariant 1), and `len` no longer counts the last one.
        unsafe {
            Some((
                take(&self.values, row, self.len),
                take(&self.added, row, self.len),
                take(&self.changed, row, self.len),
            ))
        }
    }
}

/// The store of one component type, whichever it is.
///
/// Invariant: `store` is a `Columns<T>` for the `T` with the id `ty`.
pub(crate) struct AnyStore {
    ty: TypeId,
    store: Box<dyn Store>,
}

impl AnyStore {
    /// An empty store of `T`.
    pub(crate) fn new<T: Component>() -> Self {
        Self {
            ty: TypeId::of::<T>(),
            store: Box::new(Columns::<T>::default()),
        }
    }

    pub(crate) const fn ty(&self) -> TypeId {
        self.ty
    }

    /// The store without its type.
    #[inline(always)]
    pub(crate) fn erased(&self) -> &dyn Store {
        self.store.as_ref()
    }

    #[inline(always)]
    pub(crate) fn erased_mut(&mut self) -> &mut dyn Store {
        self.store.as_mut()
    }

    /// The store, if it is the one of `T`.
    #[inline(always)]
    pub(crate) fn typed<T: Component>(&self) -> Option<&Columns<T>> {
        if self.ty != TypeId::of::<T>() {
            return None;
        }
        // SAFETY: the box holds a `Columns<T>` (the invariant), which is borrowed like `self`.
        Some(unsafe { &*ptr::from_ref(self.erased()).cast::<Columns<T>>() })
    }

    /// The store, mutably, if it is the one of `T`.
    #[inline(always)]
    pub(crate) fn typed_mut<T: Component>(&mut self) -> Option<&mut Columns<T>> {
        if self.ty != TypeId::of::<T>() {
            return None;
        }
        // SAFETY: the box holds a `Columns<T>` (the invariant), which is borrowed like `self`.
        Some(unsafe { &mut *ptr::from_mut(self.erased_mut()).cast::<Columns<T>>() })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::MutexGuard;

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
        assert_eq!(src.len(), 3);
    }

    #[test]
    fn a_column_is_send_and_sync_only_if_its_values_are() {
        const fn send<T: Send>() {}
        const fn sync<T: Sync>() {}
        const {
            send::<ColumnData<Cell<u8>>>();
            sync::<ColumnData<MutexGuard<'static, u8>>>();
        }

        /// Implemented twice for a type that is `Send`: naming the method is then ambiguous.
        trait NotSend<A> {
            fn check() {}
        }
        impl<T> NotSend<()> for T {}
        impl<T: Send> NotSend<u8> for T {}
        /// The same for `Sync`.
        trait NotSync<A> {
            fn check() {}
        }
        impl<T> NotSync<()> for T {}
        impl<T: Sync> NotSync<u8> for T {}
        <ColumnData<MutexGuard<'static, u8>> as NotSend<_>>::check();
        <ColumnData<Cell<u8>> as NotSync<_>>::check();
    }

    #[test]
    fn a_store_is_given_out_as_its_own_type_only() {
        let mut store = AnyStore::new::<u32>();
        assert!(store.typed::<u32>().is_some() && store.typed_mut::<u32>().is_some());
        assert!(store.typed::<i32>().is_none() && store.typed_mut::<i32>().is_none());
        assert_eq!(store.ty(), TypeId::of::<u32>());
    }

    #[test]
    fn dropping_a_column_drops_every_value_once() {
        let value = Rc::new(());
        let mut from = ColumnData::default();
        let mut to = ColumnData::default();
        for tick in 0..100 {
            from.push(Rc::clone(&value), tick, tick);
        }
        for row in [99, 0, 50, 96] {
            assert!(from.move_row(row, &mut to));
        }
        drop(from.swap_remove(95));
        drop(from.swap_remove(0));
        assert_eq!((from.len(), to.len()), (94, 4));
        assert_eq!(Rc::strong_count(&value), 99);
        drop(from);
        assert_eq!(Rc::strong_count(&value), 5);
        assert_eq!(to.added(), [99, 0, 50, 96]);
        drop(to);
        assert_eq!(Rc::strong_count(&value), 1);
    }
}
