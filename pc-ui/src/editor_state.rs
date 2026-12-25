use ultimate_engine_core::api::App;
use ultimate_engine_core::api::basic::{
    Mesh3, ObjectId, PlacementId, SceneId, Transform3, WorldError,
};

pub struct EditorState {
    pub app: App,
    pub scene: SceneId,
    pub selected: Option<PlacementId>,
    cube: ObjectId,
}

impl EditorState {
    pub fn new() -> Result<Self, WorldError> {
        let mut app = App::new();
        let world = app.world_mut();
        let cube = world.add_object("Cube", Mesh3::cube())?;
        let scene = world.add_scene("Main")?;
        let selected = Some(world.place_object(scene, cube, Transform3::identity())?);
        Ok(Self {
            app,
            scene,
            selected,
            cube,
        })
    }

    pub fn add_cube(&mut self) -> Result<(), WorldError> {
        let id =
            self.app
                .world_mut()
                .place_object(self.scene, self.cube, Transform3::identity())?;
        self.selected = Some(id);
        Ok(())
    }

    pub fn remove_selected(&mut self) {
        if let Some(id) = self.selected.take() {
            self.app
                .world_mut()
                .get_scene_mut(self.scene)
                .expect("editor scene exists")
                .remove_placement(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ultimate_engine_core::api::basic::Point3;

    #[test]
    fn adding_and_removing_placements_preserves_shared_mesh() {
        let mut editor = EditorState::new().unwrap();
        let first = editor.selected.unwrap();
        editor.add_cube().unwrap();
        let second = editor.selected.unwrap();
        assert_ne!(first, second);

        let scene = editor.app.world_mut().get_scene_mut(editor.scene).unwrap();
        scene
            .placement_mut(second)
            .unwrap()
            .transform_mut()
            .position = Point3::new(1.0, 2.0, 3.0);
        assert_eq!(
            scene.placement(first).unwrap().transform().position,
            Point3::origin()
        );

        editor.remove_selected();
        let world = editor.app.world();
        let scene = world.get_scene(editor.scene).unwrap();
        assert!(scene.placement(second).is_none());
        assert!(scene.placement(first).is_some());
        assert!(world.get_object(editor.cube).is_some());
        assert_eq!(editor.selected, None);
    }
}
