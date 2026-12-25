use super::{Mesh3, ObjectId};

/// A world-level asset (currently a mesh) that scenes can place.
#[derive(Debug, Clone, PartialEq)]
pub struct Object3 {
    id: ObjectId,
    name: String,
    mesh: Mesh3,
    revision: u64,
}

impl Object3 {
    pub(crate) fn new(id: ObjectId, name: String, mesh: Mesh3) -> Self {
        Self {
            id,
            name,
            mesh,
            revision: 0,
        }
    }

    pub const fn id(&self) -> ObjectId {
        self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn set_name(&mut self, name: impl Into<String>) {
        self.name = name.into();
    }

    pub const fn mesh(&self) -> &Mesh3 {
        &self.mesh
    }

    pub fn set_mesh(&mut self, mesh: Mesh3) {
        self.mesh = mesh;
        self.revision += 1;
    }

    /// Increases every time the mesh is replaced, so consumers can cache derived data.
    pub const fn revision(&self) -> u64 {
        self.revision
    }
}
