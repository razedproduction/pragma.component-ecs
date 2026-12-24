//! The world: entities and their components in archetype tables.

use crate::hash::TypeIdMap;
use std::any::TypeId;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

use pragma_core::graph::Resources;

use crate::archetype::{Archetype, BundleEdge, DropRow, Edge, two_mut};
use crate::bundle::{Bundle, BundleInfo, BundleRow};
use crate::component::Component;
use crate::entity::{Entities, FREE, Location};
use crate::event::EventType;
use crate::store::{ColumnAt, Store, Stores, index, new_store};
use crate::{EcsError, Entity, Event, Events, Res, Resource};

/// The archetype of entities without components; it is always the first one created.
const EMPTY: u32 = 0;

/// The id of the next world created. 2^64 worlds will not be created in one process.
static NEXT_WORLD_ID: AtomicU64 = AtomicU64::new(0);

/// A container of entities, their components and resources.
///
/// Entities with the same set of component types share an archetype table, one column per type
/// (`docs/architecture.md` §3). Adding or removing a component moves the entity to another table.
/// Resources are singletons, one value per type ([`insert_resource`](Self::insert_resource)).
/// A [`Schedule`](crate::Schedule) runs systems over the world.
///
/// Every operation that grows component storage reserves memory first (`try_reserve`): running
/// out of memory is [`EcsError::OutOfMemory`] and leaves the world unchanged. Despawning and
/// lookups never allocate.
///
/// ```
/// use pragma_ecs::{EcsError, World};
///
/// #[derive(Debug, PartialEq)]
/// struct Health(u32);
/// struct Player;
///
/// let mut world = World::new();
/// let hero = world.spawn()?;
/// world.insert(hero, Health(100))?;
/// world.insert(hero, Player)?;
///
/// if let Some(health) = world.get_mut::<Health>(hero) {
///     health.0 -= 30;
/// }
/// assert_eq!(world.get::<Health>(hero), Some(&Health(70)));
///
/// assert_eq!(world.remove::<Health>(hero)?, Some(Health(70)));
/// assert!(world.get::<Health>(hero).is_none());
///
/// world.despawn(hero)?;
/// assert!(world.is_empty());
/// assert!(matches!(world.despawn(hero), Err(EcsError::NoSuchEntity { .. })));
/// # Ok::<(), EcsError>(())
/// ```
pub struct World {
    /// Unique per world in the process; ties a query's archetype cache to its world.
    id: u64,
    entities: Entities,
    archetypes: Vec<Archetype>,
    /// The columns of every table, by component type (DECISIONS #46).
    stores: Stores,
    /// Archetype lookup by its sorted component type list.
    by_types: TypeIdMap<Vec<TypeId>, u32>,
    /// For every cached bundle transition, the columns of the bundle's types in the table
    /// reached, in tuple order ([`BundleEdge::columns`]).
    bundle_columns: Vec<ColumnAt>,
    /// The resources, and the slots a schedule lends the columns through (DECISIONS #18, #20).
    resources: Resources,
    /// The last change tick taken (DECISIONS #27).
    tick: u64,
    /// The tick of the first system of the running frame.
    frame_base: u64,
    /// Every event type of the world, in the order it was first listed; what
    /// [`update_events`](Self::update_events) updates (DECISIONS #45).
    event_types: Vec<EventType>,
}

impl Default for World {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for World {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("World")
            .field("entities", &self.len())
            .field("archetypes", &self.archetypes.len())
            .finish_non_exhaustive()
    }
}

impl World {
    /// An empty world. Does not allocate.
    #[must_use]
    pub fn new() -> Self {
        Self {
            id: NEXT_WORLD_ID.fetch_add(1, Ordering::Relaxed),
            entities: Entities::default(),
            archetypes: Vec::new(),
            stores: Stores::default(),
            by_types: TypeIdMap::default(),
            bundle_columns: Vec::new(),
            resources: Resources::new(),
            tick: 0,
            frame_base: 0,
            event_types: Vec::new(),
        }
    }

    /// The world's change tick: the tick of the most recent change (DECISIONS #27).
    ///
    /// Every mutating operation (`insert`, `get_mut`, a mutable query, a frame of a
    /// [`Schedule`](crate::Schedule)) takes newer ticks; a component's added and changed ticks
    /// are compared with the tick at which a query or a system last ran to answer
    /// [`Added<T>`](crate::Added) and [`Changed<T>`](crate::Changed).
    ///
    /// ```
    /// use pragma_ecs::World;
    ///
    /// let mut world = World::new();
    /// assert_eq!(world.change_tick(), 0);
    /// let entity = world.spawn()?;
    /// world.insert(entity, 1_u8)?;
    /// let before = world.change_tick();
    /// let _ = world.get_mut::<u8>(entity);
    /// assert!(world.change_tick() > before);
    /// # Ok::<(), pragma_ecs::EcsError>(())
    /// ```
    #[must_use]
    pub const fn change_tick(&self) -> u64 {
        self.tick
    }

    /// Sends `event` to the [`Events<T>`] resource, creating it if the world has none. Readers
    /// see it from the next frame on (DECISIONS #26).
    ///
    /// The first event of a type reserves its buffer and the type's place among the world's
    /// event types ([`update_events`](Self::update_events)) before the resource is created, which
    /// then allocates one box, as [`insert_resource`](Self::insert_resource) does (DECISIONS #20,
    /// #40, #45).
    ///
    /// ```
    /// use pragma_ecs::{EventCursor, Events, World};
    ///
    /// struct Explosion(u32);
    ///
    /// let mut world = World::new();
    /// world.send_event(Explosion(3))?;
    /// let mut cursor = EventCursor::<Explosion>::default();
    /// let events = world.resource::<Events<Explosion>>().ok_or("no events")?;
    /// assert_eq!(cursor.read(&events).map(|e| e.0).collect::<Vec<_>>(), [3]);
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`EcsError::OutOfMemory`] if the event buffer or the world's list of event types cannot
    /// grow; the event is dropped and the world is unchanged (no empty [`Events<T>`] is left
    /// behind).
    pub fn send_event<T: Event>(&mut self, event: T) -> Result<(), EcsError> {
        if let Some(events) = self.resources.get_mut::<Events<T>>() {
            register(events, self.id, &mut self.event_types)?;
            return events.send(event);
        }
        let mut events = Events::new();
        events.send(event)?;
        register(&mut events, self.id, &mut self.event_types)?;
        self.resources.insert(events);
        Ok(())
    }

    /// Updates the [`Events<T>`] of every event type of the world once, as the sync point of a
    /// [`Schedule`](crate::Schedule) does: the events of the update before the last are dropped
    /// (DECISIONS #26, #45).
    ///
    /// The event types of the world are those a schedule that ran over it uses, those a writer
    /// published into it and those sent with [`send_event`](Self::send_event); they are updated
    /// in the order they were first seen, each once, and a type whose `Events<T>` was removed is
    /// skipped. Does not allocate.
    ///
    /// Meant for a frame loop that runs several schedules per frame (phases, fixed steps), all
    /// built with [`manual_event_update`](crate::ScheduleBuilder::manual_event_update): call it
    /// once per frame, so an event lives for the frame it was published in and the next one
    /// however many schedules run. A schedule with the default automatic update also updates the
    /// types it uses at its own sync point, so mixing both shortens those events' lifetime.
    ///
    /// ```
    /// use pragma_core::prelude::{PoolConfig, ThreadPool};
    /// use pragma_ecs::{EcsError, EventReader, EventWriter, ResMut, Schedule, World};
    ///
    /// struct Hit(u32);
    /// #[derive(Default)]
    /// struct Seen(Vec<usize>);
    ///
    /// let mut fixed = Schedule::builder().manual_event_update();
    /// fixed.add_system("hit", |mut hits: EventWriter<Hit>| -> Result<(), EcsError> {
    ///     hits.send(Hit(1))
    /// })?;
    /// let mut fixed = fixed.build()?;
    /// let mut update = Schedule::builder().manual_event_update();
    /// update.add_system("count", |mut hits: EventReader<Hit>, mut seen: ResMut<Seen>| {
    ///     seen.0.push(hits.read().count());
    /// })?;
    /// let mut update = update.build()?;
    ///
    /// let mut world = World::new();
    /// world.insert_resource(Seen::default());
    /// let pool = ThreadPool::new(PoolConfig::default().with_workers(2))?;
    /// for steps in [4, 0, 0] {
    ///     for _ in 0..steps {
    ///         fixed.run(&mut world, &pool)?; // a fixed step, 0..k times per frame
    ///     }
    ///     update.run(&mut world, &pool)?;
    ///     world.update_events(); // once per frame
    /// }
    /// // Every hit of the four fixed steps is read once, in the frame they were sent.
    /// assert_eq!(world.resource::<Seen>().map(|s| s.0.clone()), Some(vec![4, 0, 0]));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn update_events(&mut self) {
        // By index: updating borrows the world mutably, and never changes the list.
        for i in 0..self.event_types.len() {
            if let Some(event) = self.event_types.get(i).copied() {
                event.update(self);
            }
        }
    }

    /// Inserts an empty [`Events<T>`] if the world has none and lists `T` among its event types
    /// (DECISIONS #45). Once both are done, one lookup and a comparison.
    pub(crate) fn ensure_events<T: Event>(&mut self) -> Result<(), EcsError> {
        if let Some(events) = self.resources.get_mut::<Events<T>>() {
            return register(events, self.id, &mut self.event_types);
        }
        let mut events = Events::<T>::new();
        register(&mut events, self.id, &mut self.event_types)?;
        self.resources.insert(events);
        Ok(())
    }

    /// Takes a new change tick for one mutating operation.
    pub(crate) fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.saturating_add(1);
        self.tick
    }

    /// Takes `count` consecutive ticks for the systems of a frame and returns the first one.
    pub(crate) fn begin_frame(&mut self, count: usize) -> u64 {
        let base = self.tick.saturating_add(1);
        let count = u64::try_from(count).unwrap_or(u64::MAX);
        self.tick = base.saturating_add(count);
        self.frame_base = base;
        base
    }

    /// The tick of the first system of the frame running over this world.
    pub(crate) const fn frame_base(&self) -> u64 {
        self.frame_base
    }

    /// Number of live entities.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.entities.len()
    }

    /// Whether the world has no live entities.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether `entity` is alive in this world.
    ///
    /// ```
    /// use pragma_ecs::World;
    ///
    /// let mut world = World::new();
    /// let entity = world.spawn()?;
    /// assert!(world.contains(entity));
    /// world.despawn(entity)?;
    /// assert!(!world.contains(entity));
    /// # Ok::<(), pragma_ecs::EcsError>(())
    /// ```
    #[must_use]
    pub fn contains(&self, entity: Entity) -> bool {
        self.entities.location(entity).is_some()
    }

    /// Creates an entity without components.
    ///
    /// Freed slots are reused with a bumped generation (see [`Entity`]). An entity that gets
    /// several components at once is cheaper to create with [`spawn_bundle`](Self::spawn_bundle).
    ///
    /// ```
    /// use pragma_ecs::World;
    ///
    /// let mut world = World::new();
    /// let a = world.spawn()?;
    /// let b = world.spawn()?;
    /// assert_ne!(a, b);
    /// assert_eq!(world.len(), 2);
    /// # Ok::<(), pragma_ecs::EcsError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`EcsError::OutOfMemory`] if storage cannot grow, [`EcsError::CapacityExhausted`] if the
    /// entity index space is used up. The world is unchanged in both cases.
    pub fn spawn(&mut self) -> Result<Entity, EcsError> {
        self.ensure_empty_table()?;
        self.place(EMPTY)
    }

    /// Creates an entity with the components of `bundle`, directly in the table of that
    /// component set (DECISIONS #35): one table write instead of one move per
    /// [`insert`](Self::insert). The components count as added and changed.
    ///
    /// ```
    /// use pragma_ecs::{Query, World};
    ///
    /// #[derive(Debug, PartialEq)]
    /// struct Position(f32, f32);
    /// #[derive(Debug, PartialEq)]
    /// struct Velocity(f32, f32);
    ///
    /// let mut world = World::new();
    /// for i in 0..3 {
    ///     world.spawn_bundle((Position(i as f32, 0.0), Velocity(1.0, 0.0)))?;
    /// }
    /// let tagged = world.spawn_bundle(("a name",))?; // a one-component bundle
    /// assert_eq!(world.get::<&str>(tagged), Some(&"a name"));
    ///
    /// let mut moving = Query::<(&Position, &Velocity)>::new()?;
    /// assert_eq!(moving.iter(&world)?.count(), 3);
    /// # Ok::<(), pragma_ecs::EcsError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`EcsError::DuplicateComponent`] if the bundle holds a component type twice,
    /// [`EcsError::OutOfMemory`] if storage cannot grow, [`EcsError::CapacityExhausted`] if the
    /// entity index space is used up. The world is unchanged (except for a possibly created
    /// empty table) and `bundle` is dropped.
    pub fn spawn_bundle<B: Bundle>(&mut self, bundle: B) -> Result<Entity, EcsError> {
        self.ensure_empty_table()?;
        let edge = self.bundle_edge::<B>(EMPTY)?;
        let tick = self.next_tick();
        let entity = self.place(edge.to)?;
        // Nothing can fail from here on: the room is reserved.
        let row = self
            .archetypes
            .get(index(edge.to))
            .map_or(0, Archetype::len);
        self.write_bundle(bundle, edge, row.saturating_sub(1), tick);
        debug_assert!(self.is_aligned(edge.to), "the bundle filled every column");
        Ok(entity)
    }

    /// Attaches the components of `bundle` to `entity`, replacing those of the same types it
    /// already has, in one move to the table of the resulting component set (DECISIONS #35).
    ///
    /// New components count as added and changed, replaced ones as changed; the replaced
    /// values are dropped.
    ///
    /// ```
    /// use pragma_ecs::World;
    ///
    /// #[derive(Debug, PartialEq)]
    /// struct Health(u32);
    /// struct Armor(u32);
    ///
    /// let mut world = World::new();
    /// let knight = world.spawn_bundle((Health(10),))?;
    /// world.insert_bundle(knight, (Health(100), Armor(5)))?;
    /// assert_eq!(world.get::<Health>(knight), Some(&Health(100)));
    /// assert!(world.get::<Armor>(knight).is_some());
    /// # Ok::<(), pragma_ecs::EcsError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`EcsError::NoSuchEntity`] if `entity` is not alive, [`EcsError::DuplicateComponent`] if
    /// the bundle holds a component type twice, [`EcsError::OutOfMemory`] if storage cannot
    /// grow. On an error the world is unchanged and `bundle` is dropped.
    pub fn insert_bundle<B: Bundle>(&mut self, entity: Entity, bundle: B) -> Result<(), EcsError> {
        let missing = || EcsError::NoSuchEntity { entity };
        let from = self.entities.location(entity).ok_or_else(missing)?;
        let edge = self.bundle_edge::<B>(from.archetype)?;
        let tick = self.next_tick();
        let row = if edge.to == from.archetype {
            from.row() // Every type is already there: replace in place.
        } else {
            self.move_entity(entity, from, edge.to)?
        };
        // Nothing can fail from here on: the room is reserved.
        self.write_bundle(bundle, edge, row, tick);
        debug_assert!(self.is_aligned(edge.to), "the bundle filled every column");
        Ok(())
    }

    /// Destroys `entity` and drops its components. Does not allocate.
    ///
    /// ```
    /// use pragma_ecs::{EcsError, World};
    ///
    /// let mut world = World::new();
    /// let rock = world.spawn_bundle(("rock", 3_u32))?;
    /// world.despawn(rock)?;
    /// assert!(!world.contains(rock));
    /// assert!(matches!(world.despawn(rock), Err(EcsError::NoSuchEntity { entity, .. }) if entity == rock));
    /// # Ok::<(), EcsError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`EcsError::NoSuchEntity`] if `entity` is not alive.
    pub fn despawn(&mut self, entity: Entity) -> Result<(), EcsError> {
        let missing = || EcsError::NoSuchEntity { entity };
        let location = self.entities.location(entity).ok_or_else(missing)?;
        let table = self
            .archetypes
            .get_mut(index(location.archetype))
            .ok_or_else(missing)?;
        let swapped = table.swap_remove_entity(location.row());
        self.entities.free(entity);
        if let Some(moved) = swapped {
            self.entities.relocate(moved, location);
        }
        // Last, because dropping a component may panic: the entity is gone by then.
        DropRow::new(&mut self.stores, table, location.row()).run();
        Ok(())
    }

    /// Attaches `value` to `entity`, or replaces the component of that type it already has.
    ///
    /// Returns the replaced component, if any. Adding a new component type moves the entity to
    /// another archetype table. A new component counts as added and changed, a replaced one as
    /// changed (DECISIONS #28).
    ///
    /// ```
    /// use pragma_ecs::World;
    ///
    /// let mut world = World::new();
    /// let entity = world.spawn()?;
    /// assert_eq!(world.insert(entity, 1_u8)?, None);
    /// assert_eq!(world.insert(entity, 2_u8)?, Some(1));
    /// assert_eq!(world.get::<u8>(entity), Some(&2));
    /// # Ok::<(), pragma_ecs::EcsError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`EcsError::NoSuchEntity`] if `entity` is not alive, [`EcsError::OutOfMemory`] if storage
    /// cannot grow. On an error the world is unchanged and `value` is dropped.
    pub fn insert<T: Component>(
        &mut self,
        entity: Entity,
        value: T,
    ) -> Result<Option<T>, EcsError> {
        let missing = || EcsError::NoSuchEntity { entity };
        let from = self.entities.location(entity).ok_or_else(missing)?;
        let tick = self.next_tick();
        let edge = self.edge(from.archetype, TypeId::of::<T>(), Some(new_store::<T>))?;
        let row = if edge.to == from.archetype {
            from.row() // The type is already there: replace in place.
        } else {
            self.move_entity(entity, from, edge.to)?
        };
        // Nothing can fail from here on: the room is reserved.
        let column = self.stores.column_mut::<T>(edge.at);
        debug_assert!(column.is_some(), "the target has a column of the type");
        let old = column.and_then(|column| column.put(row, value, tick));
        debug_assert!(self.is_aligned(edge.to), "the target is filled");
        Ok(old)
    }

    /// Detaches the component of type `T` from `entity` and returns it; `Ok(None)` if the entity
    /// has no such component.
    ///
    /// ```
    /// use pragma_ecs::World;
    ///
    /// let mut world = World::new();
    /// let entity = world.spawn()?;
    /// world.insert(entity, "name")?;
    /// assert_eq!(world.remove::<&str>(entity)?, Some("name"));
    /// assert_eq!(world.remove::<&str>(entity)?, None);
    /// # Ok::<(), pragma_ecs::EcsError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`EcsError::NoSuchEntity`] if `entity` is not alive, [`EcsError::OutOfMemory`] if storage
    /// cannot grow. On an error the world is unchanged.
    pub fn remove<T: Component>(&mut self, entity: Entity) -> Result<Option<T>, EcsError> {
        let missing = || EcsError::NoSuchEntity { entity };
        let from = self.entities.location(entity).ok_or_else(missing)?;
        let ty = TypeId::of::<T>();
        let edge = match self.table(from.archetype)?.edge(false, ty) {
            Some(edge) => edge,
            None if self.table(from.archetype)?.column(ty).is_none() => return Ok(None),
            None => self.edge(from.archetype, ty, None)?,
        };
        self.move_entity(entity, from, edge.to)?;
        // The column of the removed type is the one left behind.
        let column = self.stores.column_mut::<T>(edge.at);
        debug_assert!(column.is_some(), "the source has a column of the type");
        let taken = column.and_then(|column| column.swap_remove(from.row()));
        debug_assert!(self.is_aligned(from.archetype), "every column lost its row");
        Ok(taken.map(|(value, _, _)| value))
    }

    /// The component of type `T` of `entity`; `None` if the entity is not alive or has no such
    /// component.
    ///
    /// ```
    /// use pragma_ecs::World;
    ///
    /// let mut world = World::new();
    /// let entity = world.spawn()?;
    /// assert_eq!(world.get::<u32>(entity), None);
    /// world.insert(entity, 7_u32)?;
    /// assert_eq!(world.get::<u32>(entity), Some(&7));
    /// # Ok::<(), pragma_ecs::EcsError>(())
    /// ```
    #[must_use]
    pub fn get<T: Component>(&self, entity: Entity) -> Option<&T> {
        let location = self.entities.location(entity)?;
        let table = self.archetypes.get(index(location.archetype))?;
        let column = self.stores.column::<T>(table.column(TypeId::of::<T>())?)?;
        column.values().get(location.row())
    }

    /// A mutable reference to the component of type `T` of `entity`; `None` if the entity is
    /// not alive or has no such component.
    ///
    /// ```
    /// use pragma_ecs::World;
    ///
    /// let mut world = World::new();
    /// let entity = world.spawn()?;
    /// world.insert(entity, 7_u32)?;
    /// if let Some(value) = world.get_mut::<u32>(entity) {
    ///     *value += 1;
    /// }
    /// assert_eq!(world.get::<u32>(entity), Some(&8));
    /// # Ok::<(), pragma_ecs::EcsError>(())
    /// ```
    ///
    /// The component counts as changed (DECISIONS #28): [`Changed<T>`](crate::Changed) sees it
    /// whether or not it is actually written.
    #[must_use]
    pub fn get_mut<T: Component>(&mut self, entity: Entity) -> Option<&mut T> {
        let location = self.entities.location(entity)?;
        let tick = self.next_tick();
        let table = self.archetypes.get(index(location.archetype))?;
        let column = self
            .stores
            .column_mut::<T>(table.column(TypeId::of::<T>())?)?;
        let (value, changed) = column.get_mut(location.row())?;
        *changed = tick;
        Some(value)
    }

    /// Stores the resource `value`; returns the previous resource of this type, if any.
    ///
    /// Allocates one box for the value (fixed size, infallible, DECISIONS #20).
    ///
    /// ```
    /// use pragma_ecs::World;
    ///
    /// struct Score(u32);
    ///
    /// let mut world = World::new();
    /// assert!(world.insert_resource(Score(1)).is_none());
    /// assert_eq!(world.insert_resource(Score(2)).map(|s| s.0), Some(1));
    /// assert_eq!(world.resource::<Score>().map(|s| s.0), Some(2));
    /// ```
    pub fn insert_resource<T: Resource>(&mut self, value: T) -> Option<T> {
        self.resources.insert(value)
    }

    /// The resource of type `T`; `None` if the world has none.
    ///
    /// ```
    /// use pragma_ecs::World;
    ///
    /// let mut world = World::new();
    /// assert!(world.resource::<u64>().is_none());
    /// world.insert_resource(5_u64);
    /// assert_eq!(world.resource::<u64>().as_deref(), Some(&5));
    /// ```
    #[must_use]
    pub fn resource<T: Resource>(&self) -> Option<Res<'_, T>> {
        self.resources.get::<T>().map(Res)
    }

    /// A mutable reference to the resource of type `T`; `None` if the world has none.
    ///
    /// ```
    /// use pragma_ecs::World;
    ///
    /// let mut world = World::new();
    /// world.insert_resource(vec![1, 2]);
    /// if let Some(list) = world.resource_mut::<Vec<i32>>() {
    ///     list.push(3);
    /// }
    /// assert_eq!(world.resource::<Vec<i32>>().map(|l| l.len()), Some(3));
    /// ```
    #[must_use]
    pub fn resource_mut<T: Resource>(&mut self) -> Option<&mut T> {
        self.resources.get_mut::<T>()
    }

    /// Removes the resource of type `T` and returns it.
    ///
    /// ```
    /// use pragma_ecs::World;
    ///
    /// let mut world = World::new();
    /// world.insert_resource('x');
    /// assert_eq!(world.remove_resource::<char>(), Some('x'));
    /// assert!(!world.contains_resource::<char>());
    /// ```
    pub fn remove_resource<T: Resource>(&mut self) -> Option<T> {
        self.resources.remove::<T>()
    }

    /// Whether the world has a resource of type `T`.
    ///
    /// ```
    /// use pragma_ecs::World;
    ///
    /// let mut world = World::new();
    /// world.insert_resource(1.5_f32);
    /// assert!(world.contains_resource::<f32>());
    /// assert!(!world.contains_resource::<f64>());
    /// ```
    #[must_use]
    pub fn contains_resource<T: Resource>(&self) -> bool {
        self.resources.contains::<T>()
    }

    /// The process-unique id of this world.
    pub(crate) const fn id(&self) -> u64 {
        self.id
    }

    /// The resources, including the slots a schedule lends columns through.
    pub(crate) fn resources_mut(&mut self) -> &mut Resources {
        &mut self.resources
    }

    /// The stores and the resources at once, to lend columns (DECISIONS #18).
    pub(crate) fn lend_parts(&mut self) -> (&mut Stores, &mut Resources) {
        (&mut self.stores, &mut self.resources)
    }

    /// The archetype tables, indexed by archetype id. Tables are only ever appended.
    pub(crate) fn archetypes(&self) -> &[Archetype] {
        &self.archetypes
    }

    pub(crate) const fn stores(&self) -> &Stores {
        &self.stores
    }

    /// The archetype tables and, mutably, the columns of all of them.
    pub(crate) fn table_parts(&mut self) -> (&[Archetype], &mut Stores) {
        (&self.archetypes, &mut self.stores)
    }

    fn table(&self, id: u32) -> Result<&Archetype, EcsError> {
        self.archetypes
            .get(index(id))
            .ok_or(EcsError::CapacityExhausted)
    }

    /// Whether the columns of table `id` are parallel to its entities (a debug check).
    fn is_aligned(&self, id: u32) -> bool {
        self.archetypes
            .get(index(id))
            .is_some_and(|table| table.is_aligned(&self.stores))
    }

    /// Creates an entity in the next row of table `to`, whose columns the caller fills: room for
    /// the row is reserved.
    fn place(&mut self, to: u32) -> Result<Entity, EcsError> {
        let table = self
            .archetypes
            .get_mut(index(to))
            .ok_or(EcsError::CapacityExhausted)?;
        table.reserve_row(&mut self.stores)?;
        let entity = self.entities.alloc(Location::new(to, table.len())?)?;
        table.push_entity(entity);
        Ok(entity)
    }

    /// Moves `entity` from `from` to the next row of table `to` with the components both tables
    /// have, and returns that row. The caller fills the other columns of `to` (room for the row
    /// is reserved) and empties those of the source.
    fn move_entity(&mut self, entity: Entity, from: Location, to: u32) -> Result<usize, EcsError> {
        let (source, dest) = two_mut(&mut self.archetypes, index(from.archetype), index(to))
            .ok_or(EcsError::NoSuchEntity { entity })?;
        dest.reserve_row(&mut self.stores)?;
        let row = dest.len();
        let location = Location::new(to, row)?;
        // Nothing can fail from here on: the room is reserved.
        let left = source.move_row(from.row(), dest, &mut self.stores);
        debug_assert!(left <= 1, "only a removed type is left behind");
        dest.push_entity(entity);
        let swapped = source.swap_remove_entity(from.row());
        let relocated = self.entities.relocate(entity, location);
        debug_assert!(relocated, "{entity} is alive");
        if let Some(moved) = swapped {
            let relocated = self.entities.relocate(moved, from);
            debug_assert!(relocated, "{moved} is alive");
        }
        Ok(row)
    }

    /// Writes `bundle` into `row` of the table its transition `edge` reached.
    fn write_bundle<B: Bundle>(&mut self, bundle: B, edge: BundleEdge, row: usize, tick: u64) {
        let columns = self.bundle_columns.get(edge.columns..).unwrap_or(&[]);
        bundle.write(&mut BundleRow::new(&mut self.stores, columns, row, tick));
    }

    /// The transition from `source` by adding (`add` is the constructor of the type's store) or
    /// removing the component type `ty`, which the table must have; the table reached is created
    /// if it does not exist yet.
    fn edge(
        &mut self,
        source: u32,
        ty: TypeId,
        add: Option<fn() -> Box<dyn Store>>,
    ) -> Result<Edge, EcsError> {
        let table = self.table(source)?;
        if let Some(edge) = table.edge(add.is_some(), ty) {
            return Ok(edge);
        }
        match table.column(ty) {
            // Not cached: replacing a component does not allocate.
            Some(at) if add.is_some() => Ok(Edge { to: source, at }),
            present => self.find_edge(source, ty, add, present),
        }
    }

    /// The part of [`edge`](Self::edge) that runs once per transition: finds and caches it.
    #[cold]
    fn find_edge(
        &mut self,
        source: u32,
        ty: TypeId,
        add: Option<fn() -> Box<dyn Store>>,
        removed: Option<ColumnAt>,
    ) -> Result<Edge, EcsError> {
        let entities = self.entities.len();
        let oom = |_| EcsError::OutOfMemory { entities };
        let table = self.table(source)?;
        let mut types = Vec::new();
        types
            .try_reserve_exact(table.types().len().saturating_add(1))
            .map_err(oom)?;
        types.extend(table.types().iter().copied().filter(|t| *t != ty));
        if add.is_some() {
            types.insert(types.partition_point(|t| *t < ty), ty);
        }
        let to = match self.by_types.get(types.as_slice()) {
            Some(&to) => to,
            None => {
                if let Some(new) = add {
                    self.stores
                        .ensure(ty, new)
                        .ok_or(EcsError::OutOfMemory { entities })?;
                }
                self.push_archetype(types)?
            }
        };
        let at = match removed {
            Some(at) => at,
            None => self
                .table(to)?
                .column(ty)
                .ok_or(EcsError::CapacityExhausted)?,
        };
        let edge = Edge { to, at };
        if let Some(table) = self.archetypes.get_mut(index(source)) {
            table.cache_edge(add.is_some(), ty, edge);
        }
        Ok(edge)
    }

    /// Creates the archetype of entities without components if the world has none yet.
    fn ensure_empty_table(&mut self) -> Result<(), EcsError> {
        if self.archetypes.is_empty() {
            let created = self.push_archetype(Vec::new())?;
            debug_assert_eq!(created, EMPTY);
        }
        Ok(())
    }

    /// The transition from `source` by inserting a bundle `B`; the table reached is created if it
    /// does not exist yet (DECISIONS #35).
    fn bundle_edge<B: Bundle>(&mut self, source: u32) -> Result<BundleEdge, EcsError> {
        match self.table(source)?.bundle_edge(TypeId::of::<B>()) {
            Some(edge) => Ok(edge),
            None => self.find_bundle_edge::<B>(source),
        }
    }

    /// The part of [`bundle_edge`](Self::bundle_edge) that runs once per transition.
    #[cold]
    fn find_bundle_edge<B: Bundle>(&mut self, source: u32) -> Result<BundleEdge, EcsError> {
        let entities = self.entities.len();
        let oom = |_| EcsError::OutOfMemory { entities };
        let info = BundleInfo::of::<B>(entities)?;
        let table = self.table(source)?;
        // The union of a sorted, unique list and the bundle's types.
        let mut types = Vec::new();
        types
            .try_reserve_exact(table.types().len().saturating_add(B::COUNT))
            .map_err(oom)?;
        types.extend_from_slice(table.types());
        for (ty, _) in info.components() {
            if let Err(position) = types.binary_search(&ty) {
                types.insert(position, ty);
            }
        }

        let to = if types.as_slice() == table.types() {
            source
        } else if let Some(&to) = self.by_types.get(types.as_slice()) {
            to
        } else {
            for (ty, new) in info.components() {
                self.stores
                    .ensure(ty, new)
                    .ok_or(EcsError::OutOfMemory { entities })?;
            }
            self.push_archetype(types)?
        };

        // The list of columns is needed to write the bundle, so it is kept with the transition.
        self.bundle_columns.try_reserve(B::COUNT).map_err(oom)?;
        if !self
            .archetypes
            .get_mut(index(source))
            .is_some_and(Archetype::reserve_bundle_edge)
        {
            return Err(EcsError::OutOfMemory { entities });
        }
        let columns = self.bundle_columns.len();
        let target = self
            .archetypes
            .get(index(to))
            .ok_or(EcsError::CapacityExhausted)?;
        self.bundle_columns
            .extend(info.components().filter_map(|(ty, _)| target.column(ty)));
        debug_assert_eq!(self.bundle_columns.len(), columns.saturating_add(B::COUNT));
        let edge = BundleEdge { to, columns };
        if let Some(table) = self.archetypes.get_mut(index(source)) {
            table.cache_bundle_edge(TypeId::of::<B>(), edge);
        }
        Ok(edge)
    }

    /// Adds an archetype table for `types` (sorted, unique), each of which has a store, and
    /// returns its id.
    fn push_archetype(&mut self, types: Vec<TypeId>) -> Result<u32, EcsError> {
        let entities = self.entities.len();
        let oom = |_| EcsError::OutOfMemory { entities };
        let id = u32::try_from(self.archetypes.len())
            .ok()
            .filter(|id| *id != FREE)
            .ok_or(EcsError::CapacityExhausted)?;
        self.archetypes.try_reserve(1).map_err(oom)?;
        self.by_types.try_reserve(1).map_err(oom)?;
        let mut key = Vec::new();
        key.try_reserve_exact(types.len()).map_err(oom)?;
        key.extend_from_slice(&types);
        let mut columns = Vec::new();
        columns.try_reserve_exact(types.len()).map_err(oom)?;
        for ty in &types {
            let at = self.stores.reserve_table(*ty, entities)?;
            columns.push(at);
        }
        // Nothing can fail from here on.
        for at in &columns {
            if let Some(store) = self.stores.get_mut(at.store) {
                store.push_table();
            }
        }
        self.by_types.insert(key, id);
        self.archetypes.push(Archetype::new(types, columns));
        Ok(id)
    }
}

/// Lists `T` among the event types `types` of world `world`, once; `events` remembers it, so the
/// list is searched only the first time an `Events<T>` meets the world (DECISIONS #45).
///
/// # Errors
///
/// [`EcsError::OutOfMemory`] if the list cannot grow; nothing is changed.
fn register<T: Event>(
    events: &mut Events<T>,
    world: u64,
    types: &mut Vec<EventType>,
) -> Result<(), EcsError> {
    if events.registered_in(world) {
        return Ok(());
    }
    let event = EventType::of::<T>();
    if !types.contains(&event) {
        types
            .try_reserve(1)
            .map_err(|_| EcsError::OutOfMemory { entities: 0 })?;
        types.push(event);
    }
    events.set_registered(world);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq)]
    struct A(u32);
    #[derive(Debug, PartialEq)]
    struct B(&'static str);
    #[derive(Debug, PartialEq)]
    struct Marker;

    #[test]
    fn components_survive_table_moves() {
        let mut world = World::new();
        let e0 = world.spawn().unwrap();
        let e1 = world.spawn().unwrap();
        let e2 = world.spawn().unwrap();
        for (i, e) in [e0, e1, e2].into_iter().enumerate() {
            world.insert(e, A(u32::try_from(i).unwrap())).unwrap();
            world.insert(e, B("b")).unwrap();
        }
        // Moving e0 out of the {A, B} table swaps e2 into its row.
        world.insert(e0, Marker).unwrap();
        assert_eq!(world.get::<A>(e2), Some(&A(2)));
        assert_eq!(world.get::<A>(e0), Some(&A(0)));
        assert_eq!(world.get::<Marker>(e0), Some(&Marker));
        assert_eq!(world.get::<Marker>(e1), None);

        assert_eq!(world.remove::<A>(e1).unwrap(), Some(A(1)));
        assert_eq!(world.get::<B>(e1), Some(&B("b")));
        assert_eq!(world.get::<A>(e2), Some(&A(2)));

        world.despawn(e2).unwrap();
        assert_eq!(world.get::<A>(e2), None);
        assert_eq!(world.len(), 2);
    }

    #[test]
    fn transitions_reuse_tables() {
        let mut world = World::new();
        let a = world.spawn().unwrap();
        let b = world.spawn().unwrap();
        world.insert(a, A(1)).unwrap();
        world.insert(a, B("x")).unwrap();
        world.insert(b, B("y")).unwrap();
        world.insert(b, A(2)).unwrap();
        // {}, {A}, {A, B}, {B}: the order of insertion does not create a second {A, B}.
        assert_eq!(world.archetypes.len(), 4);
        world.remove::<B>(a).unwrap();
        world.remove::<A>(b).unwrap();
        assert_eq!(world.archetypes.len(), 4);
    }

    #[test]
    fn bundles_go_straight_to_their_final_table() {
        let mut world = World::new();
        let a = world.spawn_bundle((A(1), B("a"))).unwrap();
        // {} and {A, B} only: no intermediate tables.
        assert_eq!(world.archetypes.len(), 2);
        let b = world.spawn_bundle((B("b"), A(2))).unwrap();
        assert_eq!(
            world.archetypes.len(),
            2,
            "the order in the tuple does not matter"
        );
        let empty = world.spawn_bundle(()).unwrap();
        assert_eq!(world.entities.location(empty).unwrap().archetype, EMPTY);

        // Replace one, add one: a single move to {A, B, Marker}.
        world.insert_bundle(a, (A(10), Marker)).unwrap();
        assert_eq!(world.archetypes.len(), 3);
        assert_eq!(
            (world.get::<A>(a), world.get::<B>(a), world.get::<Marker>(a)),
            (Some(&A(10)), Some(&B("a")), Some(&Marker))
        );
        // `b` took `a`'s old row.
        assert_eq!(world.get::<A>(b), Some(&A(2)));
        // Every type present: replaced in place, no move.
        world.insert_bundle(b, (A(20), B("bb"))).unwrap();
        assert_eq!(world.get::<B>(b), Some(&B("bb")));
        world.insert_bundle(empty, (Marker,)).unwrap();
        assert_eq!(world.archetypes.len(), 4);

        let dup = Err(EcsError::DuplicateComponent {
            component: std::any::type_name::<A>(),
        });
        assert_eq!(world.spawn_bundle((A(0), A(1))).map(drop), dup.clone());
        assert_eq!(world.insert_bundle(a, (A(0), Marker, A(1))), dup);
        assert_eq!(world.len(), 3);
        world.despawn(a).unwrap();
        assert_eq!(
            world.insert_bundle(a, (Marker,)),
            Err(EcsError::NoSuchEntity { entity: a })
        );
        assert!(world.archetypes.iter().all(|t| t.is_aligned(&world.stores)));
    }

    #[test]
    fn stale_entities_are_rejected() {
        let mut world = World::new();
        let old = world.spawn().unwrap();
        world.insert(old, A(1)).unwrap();
        world.despawn(old).unwrap();
        let new = world.spawn().unwrap();
        assert_eq!(old.index(), new.index());

        let gone = Err(EcsError::NoSuchEntity { entity: old });
        assert_eq!(world.insert(old, A(2)), gone);
        assert_eq!(
            world.remove::<A>(old),
            Err(EcsError::NoSuchEntity { entity: old })
        );
        assert_eq!(
            world.despawn(old),
            Err(EcsError::NoSuchEntity { entity: old })
        );
        assert_eq!(world.get::<A>(old), None);
        assert_eq!(world.get::<A>(new), None);
        assert!(format!("{world:?}").starts_with("World { entities: 1"));
    }
}
