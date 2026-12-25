use std::collections::BTreeMap;

use super::{ObjectId, Transform3};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SceneId(u64);

impl SceneId {
    pub(crate) const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PlacementId(u64);

impl PlacementId {
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// An object of the world placed in a scene at a given transform.
#[derive(Debug, Clone, PartialEq)]
pub struct Placement3 {
    id: PlacementId,
    object: ObjectId,
    transform: Transform3,
}

impl Placement3 {
    pub const fn id(&self) -> PlacementId {
        self.id
    }

    pub const fn object(&self) -> ObjectId {
        self.object
    }

    pub const fn transform(&self) -> &Transform3 {
        &self.transform
    }

    pub fn transform_mut(&mut self) -> &mut Transform3 {
        &mut self.transform
    }
}

/// Describes where world objects are located; the objects themselves live in the world.
#[derive(Debug, Clone, PartialEq)]
pub struct Scene3 {
    id: SceneId,
    name: String,
    placements: BTreeMap<PlacementId, Placement3>,
    next_placement_id: u64,
}

impl Scene3 {
    pub(crate) fn new(id: SceneId, name: String) -> Self {
        Self {
            id,
            name,
            placements: BTreeMap::new(),
            next_placement_id: 0,
        }
    }

    pub const fn id(&self) -> SceneId {
        self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn set_name(&mut self, name: impl Into<String>) {
        self.name = name.into();
    }

    pub(crate) fn place(&mut self, object: ObjectId, transform: Transform3) -> Option<PlacementId> {
        let next = self.next_placement_id.checked_add(1)?;
        let id = PlacementId(self.next_placement_id);
        self.next_placement_id = next;
        self.placements.insert(
            id,
            Placement3 {
                id,
                object,
                transform,
            },
        );
        Some(id)
    }

    pub(crate) fn remove_object(&mut self, object: ObjectId) {
        self.placements.retain(|_, p| p.object != object);
    }

    pub fn placement(&self, id: PlacementId) -> Option<&Placement3> {
        self.placements.get(&id)
    }

    pub fn placement_mut(&mut self, id: PlacementId) -> Option<&mut Placement3> {
        self.placements.get_mut(&id)
    }

    pub fn remove_placement(&mut self, id: PlacementId) -> Option<Placement3> {
        self.placements.remove(&id)
    }

    pub fn placements(&self) -> impl Iterator<Item = &Placement3> {
        self.placements.values()
    }

    pub fn len(&self) -> usize {
        self.placements.len()
    }

    pub fn is_empty(&self) -> bool {
        self.placements.is_empty()
    }
}
