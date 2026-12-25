use std::collections::{BTreeMap, HashMap};
use std::fmt;

use super::{Mesh3, Object3, ObjectId, PlacementId, Scene3, SceneId, Transform3};

/// The whole project: every object (mesh) and every scene that places them.
#[derive(Debug, Default)]
pub struct World3 {
    objects: HashMap<ObjectId, Object3>,
    scenes: BTreeMap<SceneId, Scene3>,
    next_object_id: u64,
    next_scene_id: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorldError {
    ObjectIdExhausted,
    SceneIdExhausted,
    PlacementIdExhausted,
    UnknownObject(ObjectId),
    UnknownScene(SceneId),
}

impl fmt::Display for WorldError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ObjectIdExhausted => formatter.write_str("world ran out of object IDs"),
            Self::SceneIdExhausted => formatter.write_str("world ran out of scene IDs"),
            Self::PlacementIdExhausted => formatter.write_str("scene ran out of placement IDs"),
            Self::UnknownObject(id) => write!(formatter, "no object with ID {}", id.get()),
            Self::UnknownScene(id) => write!(formatter, "no scene with ID {}", id.get()),
        }
    }
}

impl std::error::Error for WorldError {}

impl World3 {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_object(
        &mut self,
        name: impl Into<String>,
        mesh: Mesh3,
    ) -> Result<ObjectId, WorldError> {
        let next_id = self
            .next_object_id
            .checked_add(1)
            .ok_or(WorldError::ObjectIdExhausted)?;
        let id = ObjectId::new(self.next_object_id);
        self.next_object_id = next_id;
        self.objects
            .insert(id, Object3::new(id, name.into(), mesh));
        Ok(id)
    }

    pub fn get_object(&self, id: ObjectId) -> Option<&Object3> {
        self.objects.get(&id)
    }

    pub fn get_object_mut(&mut self, id: ObjectId) -> Option<&mut Object3> {
        self.objects.get_mut(&id)
    }

    /// Removes the object and every placement of it in all scenes.
    pub fn remove_object(&mut self, id: ObjectId) -> Option<Object3> {
        let object = self.objects.remove(&id)?;
        for scene in self.scenes.values_mut() {
            scene.remove_object(id);
        }
        Some(object)
    }

    pub fn objects(&self) -> impl Iterator<Item = &Object3> {
        self.objects.values()
    }

    pub fn objects_mut(&mut self) -> impl Iterator<Item = &mut Object3> {
        self.objects.values_mut()
    }

    pub fn len(&self) -> usize {
        self.objects.len()
    }

    pub fn is_empty(&self) -> bool {
        self.objects.is_empty() && self.scenes.is_empty()
    }

    pub fn add_scene(&mut self, name: impl Into<String>) -> Result<SceneId, WorldError> {
        let next_id = self
            .next_scene_id
            .checked_add(1)
            .ok_or(WorldError::SceneIdExhausted)?;
        let id = SceneId::new(self.next_scene_id);
        self.next_scene_id = next_id;
        self.scenes.insert(id, Scene3::new(id, name.into()));
        Ok(id)
    }

    pub fn get_scene(&self, id: SceneId) -> Option<&Scene3> {
        self.scenes.get(&id)
    }

    pub fn get_scene_mut(&mut self, id: SceneId) -> Option<&mut Scene3> {
        self.scenes.get_mut(&id)
    }

    pub fn remove_scene(&mut self, id: SceneId) -> Option<Scene3> {
        self.scenes.remove(&id)
    }

    pub fn scenes(&self) -> impl Iterator<Item = &Scene3> {
        self.scenes.values()
    }

    /// Places an existing object into a scene; an object can be placed many times.
    pub fn place_object(
        &mut self,
        scene: SceneId,
        object: ObjectId,
        transform: Transform3,
    ) -> Result<PlacementId, WorldError> {
        if !self.objects.contains_key(&object) {
            return Err(WorldError::UnknownObject(object));
        }
        self.scenes
            .get_mut(&scene)
            .ok_or(WorldError::UnknownScene(scene))?
            .place(object, transform)
            .ok_or(WorldError::PlacementIdExhausted)
    }
}

#[cfg(test)]
mod tests {
    use super::{WorldError, World3};
    use crate::api::basic::{Mesh3, Point3, Transform3, Vector3};

    #[test]
    fn objects_have_stable_ids() {
        let mut world = World3::new();
        let first_id = world.add_object("Cube", Mesh3::cube()).unwrap();
        assert_eq!(world.get_object(first_id).unwrap().name(), "Cube");

        assert!(world.remove_object(first_id).is_some());
        assert!(world.get_object(first_id).is_none());

        let second_id = world.add_object("Other", Mesh3::cube()).unwrap();
        assert!(second_id.get() > first_id.get());
    }

    #[test]
    fn scenes_place_shared_objects_independently() {
        let mut world = World3::new();
        let cube = world.add_object("Cube", Mesh3::cube()).unwrap();
        let a = world.add_scene("A").unwrap();
        let b = world.add_scene("B").unwrap();

        let moved = Transform3::new(
            Point3::new(1.0, 2.0, 3.0),
            Vector3::zero(),
            Vector3::new(1.0, 1.0, 1.0),
        );
        let in_a = world.place_object(a, cube, moved).unwrap();
        world.place_object(a, cube, Transform3::identity()).unwrap();
        world.place_object(b, cube, Transform3::identity()).unwrap();

        assert_eq!(world.get_scene(a).unwrap().len(), 2);
        assert_eq!(
            world.get_scene(a).unwrap().placement(in_a).unwrap().transform().position,
            Point3::new(1.0, 2.0, 3.0)
        );

        world.remove_object(cube);
        assert!(world.get_scene(a).unwrap().is_empty());
        assert!(world.get_scene(b).unwrap().is_empty());
    }

    #[test]
    fn placing_requires_existing_object_and_scene() {
        let mut world = World3::new();
        let scene = world.add_scene("Scene").unwrap();
        let cube = world.add_object("Cube", Mesh3::cube()).unwrap();
        let removed = world.add_object("Gone", Mesh3::cube()).unwrap();
        world.remove_object(removed);

        assert_eq!(
            world.place_object(scene, removed, Transform3::identity()),
            Err(WorldError::UnknownObject(removed))
        );
        world.remove_scene(scene);
        assert_eq!(
            world.place_object(scene, cube, Transform3::identity()),
            Err(WorldError::UnknownScene(scene))
        );
    }
}
