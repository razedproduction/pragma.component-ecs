//! What a query yields ([`QueryData`]) and which entities it visits ([`QueryFilter`]).
//!
//! A query works on whole stores (DECISIONS #46): when it starts, each of its elements takes the
//! columns its component type has in *all* tables, as a typed slice, and then visits its tables
//! by the column numbers the query cached. Borrowing the stores without `unsafe` (DECISIONS #13):
//! they are walked once with `iter_mut` and offered, as [`StoreRef`]s, to every element. A write
//! takes the exclusive reference, a read turns it into a shared one that further reads copy.
//! The rows of a table are the element slices iterated in lockstep.
//!
//! Row filters ([`Added`], [`Changed`]) do not take part in that pass: they fill a mask of the
//! passing rows from the tick columns before the data columns are borrowed (DECISIONS #28).
#![forbid(unsafe_code)]

use std::any::{Any, TypeId, type_name};
use std::fmt;
use std::iter::Copied;
use std::marker::PhantomData;
use std::slice;

use pragma_core::graph::{self, TaskContext};

use crate::access::{Access, AccessKind};
use crate::change::{Mut, MutIter, MutSlice};
use crate::raw::ColumnData;
use crate::store::{ABSENT, Columns, index};
use crate::{Component, EcsError, Entity, World};

mod sealed {
    /// Keeps [`QueryData`](super::QueryData) and [`QueryFilter`](super::QueryFilter) closed:
    /// their machinery is internal and may change (DECISIONS #12).
    pub trait Sealed {}
}

pub(crate) use sealed::Sealed;

/// A store offered to the elements of a query: still exclusive, or already shared by a reading
/// element.
#[doc(hidden)]
#[derive(Debug)]
pub enum StoreRef<'w> {
    /// Nobody has taken the store yet.
    Unique(&'w mut dyn Any),
    /// A reading element has taken it; other reads copy the reference.
    Shared(&'w dyn Any),
}

/// Takes `store` for reading, leaving a shared reference for other readers.
fn take_shared<'w, T: Component>(store: &mut Option<StoreRef<'w>>) -> Option<&'w Columns<T>> {
    let shared: &'w dyn Any = match store.take()? {
        StoreRef::Unique(c) => c,
        StoreRef::Shared(c) => c,
    };
    *store = Some(StoreRef::Shared(shared));
    shared.downcast_ref()
}

/// Takes `store` for writing; `None` (the store left as is) if a reader already shares it.
fn take_unique<'w, T: Component>(store: &mut Option<StoreRef<'w>>) -> Option<&'w mut Columns<T>> {
    match store.take()? {
        StoreRef::Unique(c) => c.downcast_mut(),
        shared @ StoreRef::Shared(_) => {
            *store = Some(shared);
            None
        }
    }
}

/// The column number of a component type in one table, if the table has the type.
type SlotOf<'a> = dyn Fn(TypeId) -> Option<u32> + 'a;

/// Appends the number of the table's column of `T` to `slots`.
fn locate<T: Component>(table: &SlotOf<'_>, slots: &mut Vec<u32>) {
    slots.push(table(TypeId::of::<T>()).unwrap_or(ABSENT));
}

/// What a [`Query`](crate::Query) yields for every matching entity.
///
/// Implemented for:
///
/// | `Q` | yields | access | matches tables |
/// |---|---|---|---|
/// | `&T` | `&T` | read `T` | with `T` |
/// | `&mut T` | [`Mut<T>`] | write `T` | with `T` |
/// | `Option<&T>` | `Option<&T>` | read `T` | all |
/// | [`Entity`] | the entity id | none | all |
/// | `(Q1, Q2, …)`, up to 8 | a tuple of the items | the union | all of them |
///
/// `&mut T` yields a [`Mut<T>`], which dereferences to `T` and records a change when it is
/// written (DECISIONS #28). The trait is sealed: its methods are internal (DECISIONS #12).
///
/// ```
/// use pragma_ecs::{Entity, Query, World};
///
/// struct Position(i32);
/// struct Name(&'static str);
///
/// let mut world = World::new();
/// let a = world.spawn()?;
/// world.insert(a, Position(1))?;
/// world.insert(a, Name("a"))?;
/// let b = world.spawn()?;
/// world.insert(b, Position(2))?;
///
/// let mut query = Query::<(Entity, &mut Position, Option<&Name>)>::new()?;
/// for (entity, mut position, name) in query.iter_mut(&mut world)? {
///     position.0 *= 10;
///     assert_eq!(name.is_some(), entity == a);
/// }
/// assert_eq!(world.get::<Position>(b).map(|p| p.0), Some(20));
/// # Ok::<(), pragma_ecs::EcsError>(())
/// ```
pub trait QueryData: Sealed {
    /// The value yielded per entity; `'w` is the borrow of the world.
    type Item<'w>;

    /// The stores taken so far.
    #[doc(hidden)]
    type State<'w>: Default;

    /// The columns of every table, visited in ascending table order.
    #[doc(hidden)]
    type Cursor<'w>;

    /// The number of columns the element reads or writes per table.
    #[doc(hidden)]
    const COLUMNS: usize;

    /// The rows of one table (or of a chunk of it): one slice per element.
    #[doc(hidden)]
    type Slice<'w>: Send;

    /// Iterates the rows of a [`Slice`](Self::Slice).
    #[doc(hidden)]
    type Iter<'w>: Iterator<Item = Self::Item<'w>>;

    /// Adds the element's component access to `access`.
    #[doc(hidden)]
    fn declare(access: &mut Access) -> Result<(), EcsError>;

    /// Whether the element uses the component type `ty`.
    #[doc(hidden)]
    fn holds(ty: TypeId) -> bool;

    /// Whether a table with the component types `types` (sorted) has what the element needs.
    #[doc(hidden)]
    fn matches(types: &[TypeId]) -> bool;

    /// Appends the numbers of the element's [`COLUMNS`](Self::COLUMNS) columns in `table`.
    #[doc(hidden)]
    fn locate(table: &SlotOf<'_>, slots: &mut Vec<u32>);

    /// Offers the store of the component type `ty`; the element takes it if it needs it.
    #[doc(hidden)]
    fn offer<'w>(state: &mut Self::State<'w>, ty: TypeId, store: &mut Option<StoreRef<'w>>);

    /// Starts walking the stores taken; one that is missing has no columns.
    #[doc(hidden)]
    fn cursor<'w>(state: Self::State<'w>) -> Self::Cursor<'w>;

    /// The rows of the next table, whose column numbers are the next in `slots` and whose row
    /// entities are `entities`; `None` if a needed column is missing. A write is stamped with
    /// the change tick `tick`.
    #[doc(hidden)]
    fn rows<'w>(
        cursor: &mut Self::Cursor<'w>,
        slots: &mut slice::Iter<'_, u32>,
        entities: &'w [Entity],
        tick: u64,
    ) -> Option<Self::Slice<'w>>;

    /// Splits the rows at `mid` (clamped to the row count).
    #[doc(hidden)]
    fn split_at<'w>(slice: Self::Slice<'w>, mid: usize) -> (Self::Slice<'w>, Self::Slice<'w>);

    /// Iterates the rows.
    #[doc(hidden)]
    fn iter<'w>(slice: Self::Slice<'w>) -> Self::Iter<'w>;

    /// The borrows of the lent stores a system holds during a frame (DECISIONS #18).
    #[doc(hidden)]
    type Guard<'w>;

    /// Borrows the element's lent stores from the frame graph.
    #[doc(hidden)]
    fn acquire<'w>(ctx: &TaskContext<'w>) -> Result<Self::Guard<'w>, EcsError>;

    /// The lent store of `T`, if the element holds it.
    #[doc(hidden)]
    fn held<'a, T: Component>(guard: &'a Self::Guard<'_>) -> Option<&'a Columns<T>>;

    /// Starts walking the lent stores.
    #[doc(hidden)]
    fn lent<'a>(guard: &'a mut Self::Guard<'_>) -> Self::Cursor<'a>;
}

/// The store of `U` as the one of `T`, if they are the same type.
fn same_store<T: Component, U: Component>(store: &Columns<U>) -> Option<&Columns<T>> {
    (store as &dyn Any).downcast_ref()
}

/// The values of the next column of a reading element, if it holds the table's rows.
#[inline(always)]
fn next_shared<'w, T>(
    columns: &'w [ColumnData<T>],
    slots: &mut slice::Iter<'_, u32>,
    rows: usize,
) -> Option<&'w [T]> {
    let column = columns.get(index(*slots.next()?))?;
    Some(column.values()).filter(|values| values.len() == rows)
}

/// Walks the columns of one component type for writing.
#[doc(hidden)]
#[derive(Debug)]
pub struct MutCursor<'w, T> {
    rest: slice::IterMut<'w, ColumnData<T>>,
    /// The number of the first column of `rest`.
    next: u32,
}

impl<'w, T> MutCursor<'w, T> {
    fn new(columns: &'w mut [ColumnData<T>]) -> Self {
        Self {
            rest: columns.iter_mut(),
            next: 0,
        }
    }

    /// The column `slot`; the numbers must ascend between calls.
    #[inline(always)]
    fn advance(&mut self, slot: u32) -> Option<&'w mut ColumnData<T>> {
        let column = self.rest.nth(index(slot.checked_sub(self.next)?))?;
        self.next = slot.saturating_add(1);
        Some(column)
    }
}

/// A [`QueryData`] that only reads, so it can run on a shared `&World`
/// ([`Query::iter`](crate::Query::iter), [`Query::par_for_each`](crate::Query::par_for_each)).
///
/// Implemented for `&T`, `Option<&T>`, [`Entity`] and tuples of them.
///
/// ```
/// use pragma_ecs::{Entity, Query, ReadOnlyQueryData, World};
///
/// fn count<Q: ReadOnlyQueryData>(world: &World) -> Result<usize, pragma_ecs::EcsError> {
///     Ok(Query::<Q>::new()?.iter(world)?.count())
/// }
///
/// let mut world = World::new();
/// let entity = world.spawn()?;
/// world.insert(entity, 1_u32)?;
/// assert_eq!(count::<(Entity, &u32)>(&world)?, 1);
/// # Ok::<(), pragma_ecs::EcsError>(())
/// ```
pub trait ReadOnlyQueryData: QueryData {}

/// Restricts the entities a [`Query`](crate::Query) visits.
///
/// Implemented for `()` (no restriction), [`With<T>`] and [`Without<T>`] (whole tables, without
/// reading data), [`Added<T>`] and [`Changed<T>`] (rows, by their change ticks, DECISIONS #28),
/// and tuples of filters (up to 8; all must hold). The trait is sealed (DECISIONS #12).
///
/// ```
/// use pragma_ecs::{Entity, Query, With, Without, World};
///
/// struct Enemy;
/// struct Dead;
///
/// let mut world = World::new();
/// let alive = world.spawn()?;
/// world.insert(alive, Enemy)?;
/// let dead = world.spawn()?;
/// world.insert(dead, Enemy)?;
/// world.insert(dead, Dead)?;
///
/// let mut living = Query::<Entity, (With<Enemy>, Without<Dead>)>::new()?;
/// assert_eq!(living.iter(&world)?.collect::<Vec<_>>(), [alive]);
/// # Ok::<(), pragma_ecs::EcsError>(())
/// ```
pub trait QueryFilter: Sealed {
    /// Whether the filter keeps every row of a matching table (no row filter inside).
    #[doc(hidden)]
    const DENSE: bool;

    /// Whether a table with the component types `types` (sorted) passes the filter.
    #[doc(hidden)]
    fn matches(types: &[TypeId]) -> bool;

    /// Adds the filter's reads to `access`; a type the query's data already uses is merged.
    #[doc(hidden)]
    fn declare(access: &mut Access) -> Result<(), EcsError>;

    /// The number of tick columns the filter reads per table.
    #[doc(hidden)]
    const COLUMNS: usize;

    /// The tick columns of every table.
    #[doc(hidden)]
    type Ticks<'w>: Copy;

    /// Appends the numbers of the filter's [`COLUMNS`](Self::COLUMNS) columns in `table`.
    #[doc(hidden)]
    fn locate(table: &SlotOf<'_>, slots: &mut Vec<u32>);

    /// The tick columns of a world.
    #[doc(hidden)]
    fn ticks(world: &World) -> Self::Ticks<'_>;

    /// A row of a matching table, whose column numbers are the next in `slots`, before which no
    /// row passes the filter; `None` if no row at all does.
    #[doc(hidden)]
    fn first_pass(
        ticks: Self::Ticks<'_>,
        slots: &mut slice::Iter<'_, u32>,
        last_run: u64,
    ) -> Option<usize>;

    /// Clears the entries of `mask` (one per row, from the row `first` on, of a matching table,
    /// whose column numbers are the next in `slots`) whose row fails the filter.
    #[doc(hidden)]
    fn mask(
        ticks: Self::Ticks<'_>,
        slots: &mut slice::Iter<'_, u32>,
        last_run: u64,
        first: usize,
        mask: &mut [bool],
    );

    /// The borrows of lent stores a system holds during a frame.
    #[doc(hidden)]
    type Guard<'w>;

    /// Borrows the lent stores the filter reads that the data `Q` does not already hold.
    #[doc(hidden)]
    fn acquire<'w, Q: QueryData>(ctx: &TaskContext<'w>) -> Result<Self::Guard<'w>, EcsError>;

    /// The tick columns in the lent stores of the filter or of the data `Q`.
    #[doc(hidden)]
    fn lent<'a, Q: QueryData>(
        guard: &'a Self::Guard<'_>,
        data: &'a Q::Guard<'_>,
    ) -> Self::Ticks<'a>;
}

fn has<T: Component>(types: &[TypeId]) -> bool {
    types.binary_search(&TypeId::of::<T>()).is_ok()
}

impl<T: Component> Sealed for &T {}

impl<T: Component> QueryData for &T {
    type Item<'w> = &'w T;
    type State<'w> = Option<&'w Columns<T>>;
    type Cursor<'w> = &'w [ColumnData<T>];
    type Slice<'w> = &'w [T];
    type Iter<'w> = slice::Iter<'w, T>;

    const COLUMNS: usize = 1;

    fn declare(access: &mut Access) -> Result<(), EcsError> {
        access.add_component::<T>(AccessKind::Read)
    }

    fn holds(ty: TypeId) -> bool {
        ty == TypeId::of::<T>()
    }

    fn matches(types: &[TypeId]) -> bool {
        has::<T>(types)
    }

    fn locate(table: &SlotOf<'_>, slots: &mut Vec<u32>) {
        locate::<T>(table, slots);
    }

    fn offer<'w>(state: &mut Self::State<'w>, ty: TypeId, store: &mut Option<StoreRef<'w>>) {
        if ty == TypeId::of::<T>() && state.is_none() {
            *state = take_shared(store);
        }
    }

    fn cursor<'w>(state: Self::State<'w>) -> Self::Cursor<'w> {
        state.map_or(&[], Columns::tables)
    }

    #[inline(always)]
    fn rows<'w>(
        cursor: &mut Self::Cursor<'w>,
        slots: &mut slice::Iter<'_, u32>,
        entities: &'w [Entity],
        _: u64,
    ) -> Option<Self::Slice<'w>> {
        next_shared(cursor, slots, entities.len())
    }

    fn split_at<'w>(slice: Self::Slice<'w>, mid: usize) -> (Self::Slice<'w>, Self::Slice<'w>) {
        slice.split_at(mid.min(slice.len()))
    }

    fn iter<'w>(slice: Self::Slice<'w>) -> Self::Iter<'w> {
        slice.iter()
    }

    type Guard<'w> = graph::Res<'w, Columns<T>>;

    fn acquire<'w>(ctx: &TaskContext<'w>) -> Result<Self::Guard<'w>, EcsError> {
        ctx.read::<Columns<T>>().map_err(EcsError::graph)
    }

    fn held<'a, U: Component>(guard: &'a Self::Guard<'_>) -> Option<&'a Columns<U>> {
        same_store::<U, T>(guard)
    }

    fn lent<'a>(guard: &'a mut Self::Guard<'_>) -> Self::Cursor<'a> {
        guard.tables()
    }
}

impl<T: Component> ReadOnlyQueryData for &T {}

impl<T: Component> Sealed for &mut T {}

impl<T: Component> QueryData for &mut T {
    type Item<'w> = Mut<'w, T>;
    type State<'w> = Option<&'w mut Columns<T>>;
    type Cursor<'w> = MutCursor<'w, T>;
    type Slice<'w> = MutSlice<'w, T>;
    type Iter<'w> = MutIter<'w, T>;

    const COLUMNS: usize = 1;

    fn declare(access: &mut Access) -> Result<(), EcsError> {
        access.add_component::<T>(AccessKind::Write)
    }

    fn holds(ty: TypeId) -> bool {
        ty == TypeId::of::<T>()
    }

    fn matches(types: &[TypeId]) -> bool {
        has::<T>(types)
    }

    fn locate(table: &SlotOf<'_>, slots: &mut Vec<u32>) {
        locate::<T>(table, slots);
    }

    fn offer<'w>(state: &mut Self::State<'w>, ty: TypeId, store: &mut Option<StoreRef<'w>>) {
        if ty == TypeId::of::<T>() && state.is_none() {
            *state = take_unique(store);
        }
    }

    fn cursor<'w>(state: Self::State<'w>) -> Self::Cursor<'w> {
        MutCursor::new(state.map_or(&mut [], Columns::tables_mut))
    }

    #[inline(always)]
    fn rows<'w>(
        cursor: &mut Self::Cursor<'w>,
        slots: &mut slice::Iter<'_, u32>,
        entities: &'w [Entity],
        tick: u64,
    ) -> Option<Self::Slice<'w>> {
        let (values, ticks) = cursor.advance(*slots.next()?)?.parts_mut();
        MutSlice::new(values, ticks, tick).filter(|rows| rows.len() == entities.len())
    }

    fn split_at<'w>(slice: Self::Slice<'w>, mid: usize) -> (Self::Slice<'w>, Self::Slice<'w>) {
        slice.split_at(mid)
    }

    fn iter<'w>(slice: Self::Slice<'w>) -> Self::Iter<'w> {
        slice.into_iter()
    }

    type Guard<'w> = graph::ResMut<'w, Columns<T>>;

    fn acquire<'w>(ctx: &TaskContext<'w>) -> Result<Self::Guard<'w>, EcsError> {
        ctx.write::<Columns<T>>().map_err(EcsError::graph)
    }

    fn held<'a, U: Component>(guard: &'a Self::Guard<'_>) -> Option<&'a Columns<U>> {
        same_store::<U, T>(guard)
    }

    fn lent<'a>(guard: &'a mut Self::Guard<'_>) -> Self::Cursor<'a> {
        MutCursor::new(guard.tables_mut())
    }
}

/// The rows of an `Option<&T>` element: the column, if the table has one, and the row count.
#[doc(hidden)]
#[derive(Debug)]
pub struct OptionSlice<'w, T> {
    values: Option<&'w [T]>,
    len: usize,
}

/// Iterates an [`OptionSlice`].
#[doc(hidden)]
#[derive(Debug)]
pub struct OptionIter<'w, T> {
    values: Option<slice::Iter<'w, T>>,
    remaining: usize,
}

impl<'w, T> Iterator for OptionIter<'w, T> {
    type Item = Option<&'w T>;

    fn next(&mut self) -> Option<Self::Item> {
        self.remaining = self.remaining.checked_sub(1)?;
        Some(self.values.as_mut().and_then(Iterator::next))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<T: Component> Sealed for Option<&T> {}

impl<T: Component> QueryData for Option<&T> {
    type Item<'w> = Option<&'w T>;
    type State<'w> = Option<&'w Columns<T>>;
    type Cursor<'w> = &'w [ColumnData<T>];
    type Slice<'w> = OptionSlice<'w, T>;
    type Iter<'w> = OptionIter<'w, T>;

    const COLUMNS: usize = 1;

    fn declare(access: &mut Access) -> Result<(), EcsError> {
        access.add_component::<T>(AccessKind::Read)
    }

    fn holds(ty: TypeId) -> bool {
        ty == TypeId::of::<T>()
    }

    fn matches(_: &[TypeId]) -> bool {
        true
    }

    fn locate(table: &SlotOf<'_>, slots: &mut Vec<u32>) {
        locate::<T>(table, slots);
    }

    fn offer<'w>(state: &mut Self::State<'w>, ty: TypeId, store: &mut Option<StoreRef<'w>>) {
        <&T>::offer(state, ty, store);
    }

    fn cursor<'w>(state: Self::State<'w>) -> Self::Cursor<'w> {
        <&T>::cursor(state)
    }

    #[inline(always)]
    fn rows<'w>(
        cursor: &mut Self::Cursor<'w>,
        slots: &mut slice::Iter<'_, u32>,
        entities: &'w [Entity],
        _: u64,
    ) -> Option<Self::Slice<'w>> {
        Some(OptionSlice {
            values: next_shared(cursor, slots, entities.len()),
            len: entities.len(),
        })
    }

    fn split_at<'w>(slice: Self::Slice<'w>, mid: usize) -> (Self::Slice<'w>, Self::Slice<'w>) {
        let mid = mid.min(slice.len);
        let rest = slice.len.saturating_sub(mid);
        let (left, right) = match slice.values {
            Some(values) => {
                let (left, right) = values.split_at(mid.min(values.len()));
                (Some(left), Some(right))
            }
            None => (None, None),
        };
        (
            OptionSlice {
                values: left,
                len: mid,
            },
            OptionSlice {
                values: right,
                len: rest,
            },
        )
    }

    fn iter<'w>(slice: Self::Slice<'w>) -> Self::Iter<'w> {
        OptionIter {
            values: slice.values.map(<[T]>::iter),
            remaining: slice.len,
        }
    }

    type Guard<'w> = graph::Res<'w, Columns<T>>;

    fn acquire<'w>(ctx: &TaskContext<'w>) -> Result<Self::Guard<'w>, EcsError> {
        <&T>::acquire(ctx)
    }

    fn held<'a, U: Component>(guard: &'a Self::Guard<'_>) -> Option<&'a Columns<U>> {
        same_store::<U, T>(guard)
    }

    fn lent<'a>(guard: &'a mut Self::Guard<'_>) -> Self::Cursor<'a> {
        guard.tables()
    }
}

impl<T: Component> ReadOnlyQueryData for Option<&T> {}

impl Sealed for Entity {}

impl QueryData for Entity {
    type Item<'w> = Entity;
    type State<'w> = ();
    type Cursor<'w> = ();
    type Slice<'w> = &'w [Entity];
    type Iter<'w> = Copied<slice::Iter<'w, Entity>>;

    const COLUMNS: usize = 0;

    fn declare(_: &mut Access) -> Result<(), EcsError> {
        Ok(())
    }

    fn holds(_: TypeId) -> bool {
        false
    }

    fn matches(_: &[TypeId]) -> bool {
        true
    }

    fn locate(_: &SlotOf<'_>, _: &mut Vec<u32>) {}

    fn offer<'w>(_: &mut Self::State<'w>, _: TypeId, _: &mut Option<StoreRef<'w>>) {}

    fn cursor<'w>((): Self::State<'w>) -> Self::Cursor<'w> {}

    #[inline(always)]
    fn rows<'w>(
        (): &mut Self::Cursor<'w>,
        _: &mut slice::Iter<'_, u32>,
        entities: &'w [Entity],
        _: u64,
    ) -> Option<Self::Slice<'w>> {
        Some(entities)
    }

    fn split_at<'w>(slice: Self::Slice<'w>, mid: usize) -> (Self::Slice<'w>, Self::Slice<'w>) {
        slice.split_at(mid.min(slice.len()))
    }

    fn iter<'w>(slice: Self::Slice<'w>) -> Self::Iter<'w> {
        slice.iter().copied()
    }

    type Guard<'w> = ();

    fn acquire<'w>(_: &TaskContext<'w>) -> Result<Self::Guard<'w>, EcsError> {
        Ok(())
    }

    fn held<'a, T: Component>((): &'a Self::Guard<'_>) -> Option<&'a Columns<T>> {
        None
    }

    fn lent<'a>((): &'a mut Self::Guard<'_>) -> Self::Cursor<'a> {}
}

impl ReadOnlyQueryData for Entity {}

/// Iterates the element iterators of a tuple query in lockstep.
#[doc(hidden)]
#[derive(Debug)]
pub struct TupleIter<I>(I);

macro_rules! tuple_query {
    ($($name:ident $index:tt),+) => {
        // Both data and filter tuples.
        impl<$($name),+> Sealed for ($($name,)+) {}

        impl<$($name: QueryData),+> QueryData for ($($name,)+) {
            type Item<'w> = ($($name::Item<'w>,)+);
            type State<'w> = ($($name::State<'w>,)+);
            type Cursor<'w> = ($($name::Cursor<'w>,)+);
            type Slice<'w> = ($($name::Slice<'w>,)+);
            type Iter<'w> = TupleIter<($($name::Iter<'w>,)+)>;

            #[allow(clippy::arithmetic_side_effects, reason = "a constant: one per element")]
            const COLUMNS: usize = 0 $(+ $name::COLUMNS)+;

            fn declare(access: &mut Access) -> Result<(), EcsError> {
                $($name::declare(access)?;)+
                Ok(())
            }

            fn holds(ty: TypeId) -> bool {
                $($name::holds(ty))||+
            }

            fn matches(types: &[TypeId]) -> bool {
                $($name::matches(types))&&+
            }

            fn locate(table: &SlotOf<'_>, slots: &mut Vec<u32>) {
                $($name::locate(table, slots);)+
            }

            fn offer<'w>(
                state: &mut Self::State<'w>,
                ty: TypeId,
                store: &mut Option<StoreRef<'w>>,
            ) {
                $($name::offer(&mut state.$index, ty, store);)+
            }

            fn cursor<'w>(state: Self::State<'w>) -> Self::Cursor<'w> {
                ($($name::cursor(state.$index),)+)
            }

            #[inline(always)]
            fn rows<'w>(
                cursor: &mut Self::Cursor<'w>,
                slots: &mut slice::Iter<'_, u32>,
                entities: &'w [Entity],
                tick: u64,
            ) -> Option<Self::Slice<'w>> {
                Some(($($name::rows(&mut cursor.$index, slots, entities, tick)?,)+))
            }

            fn split_at<'w>(
                slice: Self::Slice<'w>,
                mid: usize,
            ) -> (Self::Slice<'w>, Self::Slice<'w>) {
                let halves = ($($name::split_at(slice.$index, mid),)+);
                (($(halves.$index.0,)+), ($(halves.$index.1,)+))
            }

            fn iter<'w>(slice: Self::Slice<'w>) -> Self::Iter<'w> {
                TupleIter(($($name::iter(slice.$index),)+))
            }

            type Guard<'w> = ($($name::Guard<'w>,)+);

            fn acquire<'w>(ctx: &TaskContext<'w>) -> Result<Self::Guard<'w>, EcsError> {
                Ok(($($name::acquire(ctx)?,)+))
            }

            fn held<'a, T: Component>(guard: &'a Self::Guard<'_>) -> Option<&'a Columns<T>> {
                None$(.or_else(|| $name::held(&guard.$index)))+
            }

            fn lent<'a>(guard: &'a mut Self::Guard<'_>) -> Self::Cursor<'a> {
                ($($name::lent(&mut guard.$index),)+)
            }
        }

        impl<$($name: ReadOnlyQueryData),+> ReadOnlyQueryData for ($($name,)+) {}

        impl<$($name: Iterator),+> Iterator for TupleIter<($($name,)+)> {
            type Item = ($($name::Item,)+);

            #[inline(always)]
            fn next(&mut self) -> Option<Self::Item> {
                Some(($(self.0.$index.next()?,)+))
            }
        }

        impl<$($name: QueryFilter),+> QueryFilter for ($($name,)+) {
            const DENSE: bool = $($name::DENSE)&&+;

            fn matches(types: &[TypeId]) -> bool {
                $($name::matches(types))&&+
            }

            fn declare(access: &mut Access) -> Result<(), EcsError> {
                $($name::declare(access)?;)+
                Ok(())
            }

            #[allow(clippy::arithmetic_side_effects, reason = "a constant: one per filter")]
            const COLUMNS: usize = 0 $(+ $name::COLUMNS)+;

            type Ticks<'w> = ($($name::Ticks<'w>,)+);

            fn locate(table: &SlotOf<'_>, slots: &mut Vec<u32>) {
                $($name::locate(table, slots);)+
            }

            fn ticks(world: &World) -> Self::Ticks<'_> {
                ($($name::ticks(world),)+)
            }

            #[inline(always)]
            fn first_pass(
                ticks: Self::Ticks<'_>,
                slots: &mut slice::Iter<'_, u32>,
                last_run: u64,
            ) -> Option<usize> {
                // All before the first `?`: every filter takes its numbers.
                let first = ($($name::first_pass(ticks.$index, slots, last_run),)+);
                Some(0_usize$(.max(first.$index?))+)
            }

            #[inline(always)]
            fn mask(
                ticks: Self::Ticks<'_>,
                slots: &mut slice::Iter<'_, u32>,
                last_run: u64,
                first: usize,
                mask: &mut [bool],
            ) {
                $($name::mask(ticks.$index, slots, last_run, first, mask);)+
            }

            type Guard<'w> = ($($name::Guard<'w>,)+);

            fn acquire<'w, Q: QueryData>(
                ctx: &TaskContext<'w>,
            ) -> Result<Self::Guard<'w>, EcsError> {
                Ok(($($name::acquire::<Q>(ctx)?,)+))
            }

            fn lent<'a, Q: QueryData>(
                guard: &'a Self::Guard<'_>,
                data: &'a Q::Guard<'_>,
            ) -> Self::Ticks<'a> {
                ($($name::lent::<Q>(&guard.$index, data),)+)
            }
        }
    };
}

tuple_query!(A 0);
tuple_query!(A 0, B 1);
tuple_query!(A 0, B 1, C 2);
tuple_query!(A 0, B 1, C 2, D 3);
tuple_query!(A 0, B 1, C 2, D 3, E 4);
tuple_query!(A 0, B 1, C 2, D 3, E 4, F 5);
tuple_query!(A 0, B 1, C 2, D 3, E 4, F 5, G 6);
tuple_query!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7);

impl Sealed for () {}

/// The filter methods of filters that look at whole tables only.
macro_rules! table_filter {
    () => {
        const DENSE: bool = true;

        fn declare(_: &mut Access) -> Result<(), EcsError> {
            Ok(())
        }

        const COLUMNS: usize = 0;

        type Ticks<'w> = ();

        fn locate(_: &SlotOf<'_>, _: &mut Vec<u32>) {}

        fn ticks(_: &World) -> Self::Ticks<'_> {}

        fn first_pass((): (), _: &mut slice::Iter<'_, u32>, _: u64) -> Option<usize> {
            Some(0)
        }

        fn mask((): (), _: &mut slice::Iter<'_, u32>, _: u64, _: usize, _: &mut [bool]) {}

        type Guard<'w> = ();

        fn acquire<'w, Q: QueryData>(_: &TaskContext<'w>) -> Result<Self::Guard<'w>, EcsError> {
            Ok(())
        }

        fn lent<'a, Q: QueryData>((): &'a Self::Guard<'_>, _: &'a Q::Guard<'_>) -> Self::Ticks<'a> {
        }
    };
}

impl QueryFilter for () {
    table_filter!();

    fn matches(_: &[TypeId]) -> bool {
        true
    }
}

/// How many ticks a change filter compares at once while it looks for the first new one.
const TICK_BLOCK: usize = 128;

/// A [`QueryFilter`]: only entities that have a `T` component, whose value is not read.
///
/// ```
/// use pragma_ecs::{Query, With, World};
///
/// struct Health(u32);
/// struct Player;
///
/// let mut world = World::new();
/// let player = world.spawn()?;
/// world.insert(player, Health(10))?;
/// world.insert(player, Player)?;
/// let monster = world.spawn()?;
/// world.insert(monster, Health(50))?;
///
/// let mut players = Query::<&Health, With<Player>>::new()?;
/// let total: u32 = players.iter(&world)?.map(|h| h.0).sum();
/// assert_eq!(total, 10);
/// # Ok::<(), pragma_ecs::EcsError>(())
/// ```
pub struct With<T: Component>(PhantomData<fn() -> T>);

impl<T: Component> fmt::Debug for With<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "With<{}>", type_name::<T>())
    }
}

impl<T: Component> Sealed for With<T> {}

impl<T: Component> QueryFilter for With<T> {
    table_filter!();

    fn matches(types: &[TypeId]) -> bool {
        has::<T>(types)
    }
}

/// A [`QueryFilter`]: only entities that do not have a `T` component.
///
/// ```
/// use pragma_ecs::{Query, Without, World};
///
/// struct Health(u32);
/// struct Dead;
///
/// let mut world = World::new();
/// let alive = world.spawn()?;
/// world.insert(alive, Health(10))?;
/// let dead = world.spawn()?;
/// world.insert(dead, Health(0))?;
/// world.insert(dead, Dead)?;
///
/// let mut living = Query::<&mut Health, Without<Dead>>::new()?;
/// for mut health in living.iter_mut(&mut world)? {
///     health.0 += 1;
/// }
/// assert_eq!(world.get::<Health>(alive).map(|h| h.0), Some(11));
/// assert_eq!(world.get::<Health>(dead).map(|h| h.0), Some(0));
/// # Ok::<(), pragma_ecs::EcsError>(())
/// ```
pub struct Without<T: Component>(PhantomData<fn() -> T>);

impl<T: Component> fmt::Debug for Without<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Without<{}>", type_name::<T>())
    }
}

impl<T: Component> Sealed for Without<T> {}

impl<T: Component> QueryFilter for Without<T> {
    table_filter!();

    fn matches(types: &[TypeId]) -> bool {
        !has::<T>(types)
    }
}

/// The filter methods of [`Added`] and [`Changed`]: a row passes if its `$which` tick is newer
/// than the tick of the query's last run.
macro_rules! tick_filter {
    ($which:ident) => {
        const DENSE: bool = false;

        fn matches(types: &[TypeId]) -> bool {
            has::<T>(types)
        }

        fn declare(access: &mut Access) -> Result<(), EcsError> {
            access.add_filter_read::<T>()
        }

        const COLUMNS: usize = 1;

        type Ticks<'w> = &'w [ColumnData<T>];

        fn locate(table: &SlotOf<'_>, slots: &mut Vec<u32>) {
            locate::<T>(table, slots);
        }

        fn ticks(world: &World) -> Self::Ticks<'_> {
            world.stores().columns::<T>()
        }

        #[inline(always)]
        fn first_pass(
            ticks: Self::Ticks<'_>,
            slots: &mut slice::Iter<'_, u32>,
            last_run: u64,
        ) -> Option<usize> {
            let column = ticks.get(index(*slots.next()?))?;
            // In blocks, each without a branch per row, so the loop over a block vectorizes and
            // the ticks after the first new one are read only once, by `mask`.
            let block = column.$which().chunks(TICK_BLOCK).position(|block| {
                let newer = |any, tick: &u64| any | (*tick > last_run);
                block.iter().fold(false, newer)
            })?;
            Some(block.saturating_mul(TICK_BLOCK))
        }

        #[inline(always)]
        fn mask(
            ticks: Self::Ticks<'_>,
            slots: &mut slice::Iter<'_, u32>,
            last_run: u64,
            first: usize,
            mask: &mut [bool],
        ) {
            let column = slots.next().and_then(|slot| ticks.get(index(*slot)));
            match column.and_then(|column| column.$which().get(first..)) {
                Some(ticks) if ticks.len() == mask.len() => {
                    for (keep, tick) in mask.iter_mut().zip(ticks) {
                        // `&=`, not `&&`: no branch, so the loop vectorizes.
                        *keep &= *tick > last_run;
                    }
                }
                // Unreachable: a matching table has the column.
                _ => mask.fill(false),
            }
        }

        type Guard<'w> = Option<graph::Res<'w, Columns<T>>>;

        fn acquire<'w, Q: QueryData>(ctx: &TaskContext<'w>) -> Result<Self::Guard<'w>, EcsError> {
            if Q::holds(TypeId::of::<T>()) {
                // The data's own guard has the ticks; a second borrow would conflict with it.
                Ok(None)
            } else {
                ctx.read::<Columns<T>>().map(Some).map_err(EcsError::graph)
            }
        }

        fn lent<'a, Q: QueryData>(
            guard: &'a Self::Guard<'_>,
            data: &'a Q::Guard<'_>,
        ) -> Self::Ticks<'a> {
            guard
                .as_deref()
                .or_else(|| Q::held::<T>(data))
                .map_or(&[], Columns::tables)
        }
    };
}

/// A [`QueryFilter`]: only entities whose `T` component was added since the query (or the
/// system) last ran (DECISIONS #27, #28). Reads the change ticks of `T`.
///
/// A component counts as added when it is inserted into an entity that did not have one,
/// directly or by a command; replacing it does not count. On its first run a query sees every
/// existing `T` as added.
///
/// ```
/// use pragma_ecs::{Added, Entity, Query, World};
///
/// struct Player;
///
/// let mut world = World::new();
/// let first = world.spawn()?;
/// world.insert(first, Player)?;
///
/// let mut joined = Query::<Entity, Added<Player>>::new()?;
/// assert_eq!(joined.iter(&world)?.collect::<Vec<_>>(), [first]);
/// assert_eq!(joined.iter(&world)?.count(), 0); // nothing new since
///
/// let second = world.spawn()?;
/// world.insert(second, Player)?;
/// world.insert(first, Player)?; // a replacement, not an addition
/// assert_eq!(joined.iter(&world)?.collect::<Vec<_>>(), [second]);
/// # Ok::<(), pragma_ecs::EcsError>(())
/// ```
pub struct Added<T: Component>(PhantomData<fn() -> T>);

impl<T: Component> fmt::Debug for Added<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Added<{}>", type_name::<T>())
    }
}

impl<T: Component> Sealed for Added<T> {}

impl<T: Component> QueryFilter for Added<T> {
    tick_filter!(added);
}

/// A [`QueryFilter`]: only entities whose `T` component was added or changed since the query
/// (or the system) last ran (DECISIONS #27, #28). Reads the change ticks of `T`.
///
/// A component counts as changed when it is written through a [`Mut<T>`], borrowed with
/// [`World::get_mut`](crate::World::get_mut), replaced with
/// [`World::insert`](crate::World::insert), or added. A query does not see its own changes on
/// its next run. `Query<&mut T, Changed<T>>` is allowed: the filter is evaluated before the rows
/// are borrowed.
///
/// ```
/// use pragma_ecs::{Changed, Entity, Query, World};
///
/// struct Health(u32);
///
/// let mut world = World::new();
/// let a = world.spawn()?;
/// world.insert(a, Health(10))?;
/// let b = world.spawn()?;
/// world.insert(b, Health(10))?;
///
/// let mut hurt = Query::<Entity, Changed<Health>>::new()?;
/// assert_eq!(hurt.iter(&world)?.count(), 2); // first run: everything is new
///
/// if let Some(health) = world.get_mut::<Health>(b) {
///     health.0 -= 3;
/// }
/// assert_eq!(hurt.iter(&world)?.collect::<Vec<_>>(), [b]);
/// assert_eq!(hurt.iter(&world)?.count(), 0);
/// # Ok::<(), pragma_ecs::EcsError>(())
/// ```
pub struct Changed<T: Component>(PhantomData<fn() -> T>);

impl<T: Component> fmt::Debug for Changed<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Changed<{}>", type_name::<T>())
    }
}

impl<T: Component> Sealed for Changed<T> {}

impl<T: Component> QueryFilter for Changed<T> {
    tick_filter!(changed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{ColumnAt, Stores};

    /// Stores with one column of `T` per element of `tables`.
    fn stores<T: Component + Copy>(tables: &[&[T]]) -> Stores {
        let mut stores = Stores::default();
        let id = stores
            .ensure(TypeId::of::<T>(), crate::raw::AnyStore::new::<T>)
            .unwrap();
        for (slot, values) in (0..).zip(tables) {
            stores.get_mut(id).unwrap().push_table(slot);
            let column = stores
                .column_mut::<T>(ColumnAt { store: id, slot })
                .unwrap();
            for (tick, value) in (1..).zip(*values) {
                column.push(*value, tick, tick);
            }
        }
        stores
    }

    #[test]
    fn a_shared_store_is_not_handed_out_for_writing() {
        let mut stores = stores::<u32>(&[&[1, 2]]);
        let plan = [(0, TypeId::of::<u32>())];
        let mut store = stores.unique(&plan).next().map(|(_, store)| store);
        for _ in 0..2 {
            let shared = take_shared::<u32>(&mut store).unwrap();
            assert_eq!(shared.tables()[0].values(), [1, 2]);
        }
        assert!(take_unique::<u32>(&mut store).is_none());
        assert!(matches!(store, Some(StoreRef::Shared(_))));
        assert!(take_shared::<u64>(&mut store).is_none());
    }

    #[test]
    fn a_writing_cursor_hands_out_every_column_once() {
        let mut stores = stores::<u32>(&[&[1], &[2], &[3]]);
        let mut cursor = MutCursor::new(stores.typed_mut::<u32>(0).unwrap().tables_mut());
        let first = cursor.advance(0).unwrap();
        assert!(cursor.advance(0).is_none(), "already handed out");
        let last = cursor.advance(2).unwrap();
        assert_eq!((first.values(), last.values()), (&[1][..], &[3][..]));
        assert!(cursor.advance(1).is_none(), "passed");
        assert!(cursor.advance(ABSENT).is_none());
    }

    #[test]
    fn option_slices_split_with_and_without_a_column() {
        let values = [1, 2, 3];
        let present = OptionSlice {
            values: Some(&values[..]),
            len: 3,
        };
        let (left, right) = <Option<&i32> as QueryData>::split_at(present, 2);
        let left: Vec<_> = <Option<&i32> as QueryData>::iter(left).collect();
        let right: Vec<_> = <Option<&i32> as QueryData>::iter(right).collect();
        assert_eq!(left, [Some(&1), Some(&2)]);
        assert_eq!(right, [Some(&3)]);

        let absent = OptionSlice::<i32> {
            values: None,
            len: 3,
        };
        let (left, right) = <Option<&i32> as QueryData>::split_at(absent, 5);
        assert_eq!(<Option<&i32> as QueryData>::iter(left).count(), 3);
        assert_eq!(
            <Option<&i32> as QueryData>::iter(right).size_hint(),
            (0, Some(0))
        );
    }

    #[test]
    fn tick_filters_clear_failing_rows() {
        let mut world = World::new();
        for value in [7_u32, 8, 9] {
            world.spawn_bundle((value,)).unwrap();
        }
        let mut mask = [true, true, false];
        <Changed<u32>>::mask(
            <Changed<u32>>::ticks(&world),
            &mut [0].iter(),
            1,
            0,
            &mut mask,
        );
        assert_eq!(mask, [false, true, false]);
        type Both = (Added<u32>, With<u8>);
        let mut mask = [true; 3];
        Both::mask(Both::ticks(&world), &mut [0].iter(), 2, 0, &mut mask);
        assert_eq!(mask, [false, false, true]);
        // A missing column clears everything.
        let mut mask = [true; 3];
        <Changed<u64>>::mask(
            <Changed<u64>>::ticks(&world),
            &mut [0].iter(),
            0,
            0,
            &mut mask,
        );
        assert_eq!(mask, [false; 3]);
        const { assert!(<(With<u8>, Without<u16>) as QueryFilter>::DENSE) };
        const { assert!(!<(With<u8>, Changed<u16>) as QueryFilter>::DENSE) };
        assert_eq!(format!("{:?}", Added::<u8>(PhantomData)), "Added<u8>");
    }
}
