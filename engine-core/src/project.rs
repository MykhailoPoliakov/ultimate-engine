//! The project schema, stored as a folder or a single `.ult` file (see
//! [`crate::storage`]):
//!
//! ```text
//! project.engine          manifest
//! Scenes/*.scene
//! Assets/Models/*.model
//! Assets/Materials/*.mat
//! Source/**               code
//! ```
//!
//! Saving is atomic, refuses to overwrite files changed by someone else, only
//! deletes files this project wrote earlier and keeps everything else.

use std::collections::HashMap;
use std::fmt;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::command::{Command, EditError};
use crate::id::SceneId;
use crate::material::Material;
use crate::scene::Scene;
use crate::storage::{self, Files, Format, StorageError};
use crate::world::{Asset, World};

pub const FORMAT_VERSION: u32 = 1;
pub const MANIFEST: &str = "project.engine";
/// The parts of a project the engine reads and writes.
const MANAGED: [&str; 5] = [
    MANIFEST,
    "Scenes/",
    "Assets/Models/",
    "Assets/Materials/",
    "Source/",
];

#[derive(Serialize, Deserialize)]
struct Manifest {
    format: u32,
    engine: String,
    name: String,
    default_scene: Option<SceneId>,
    #[serde(default)]
    assets: Vec<String>,
    #[serde(default)]
    materials: Vec<String>,
    #[serde(default)]
    scenes: Vec<String>,
}

#[derive(Debug)]
pub enum ProjectError {
    Storage(StorageError),
    Parse(String, String),
    Version(u32),
    Missing(String),
    Invalid(String),
    /// Files changed since they were loaded.
    ExternallyModified(Vec<String>),
    /// A different project is already at the destination.
    Exists(String),
}

impl fmt::Display for ProjectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Storage(e) => e.fmt(f),
            Self::Parse(path, e) => write!(f, "{path}: {e}"),
            Self::Version(v) => write!(
                f,
                "project format {v} is newer than supported {FORMAT_VERSION}"
            ),
            Self::Missing(path) => write!(f, "missing project file {path}"),
            Self::Invalid(e) => write!(f, "invalid project: {e}"),
            Self::ExternallyModified(files) => {
                write!(f, "changed since loading: {}", files.join(", "))
            }
            Self::Exists(path) => write!(f, "{path} already holds a project"),
        }
    }
}

impl std::error::Error for ProjectError {}

impl From<StorageError> for ProjectError {
    fn from(e: StorageError) -> Self {
        Self::Storage(e)
    }
}

fn invalid(e: EditError) -> ProjectError {
    ProjectError::Invalid(e.to_string())
}

fn hash(bytes: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

fn file_stem(name: &str, short: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(40)
        .collect();
    format!("{clean}-{short}")
}

fn encode<T: Serialize + DeserializeOwned>(path: &str, value: &T) -> Result<Vec<u8>, ProjectError> {
    let parse = |e: serde_json::Error| ProjectError::Parse(path.to_owned(), e.to_string());
    let bytes = serde_json::to_vec_pretty(value).map_err(parse)?;
    // Never write something that could not be read back.
    serde_json::from_slice::<T>(&bytes).map_err(parse)?;
    Ok(bytes)
}

fn decode<T: DeserializeOwned>(files: &Files, path: &str) -> Result<T, ProjectError> {
    let bytes = files
        .get(path)
        .ok_or_else(|| ProjectError::Missing(path.to_owned()))?;
    serde_json::from_slice(bytes).map_err(|e| ProjectError::Parse(path.to_owned(), e.to_string()))
}

fn listed<'a>(path: &'a str, folder: &str) -> Result<&'a str, ProjectError> {
    storage::check_path(path)?;
    if !path.starts_with(folder) {
        return Err(ProjectError::Invalid(format!(
            "'{path}' must be inside {folder}"
        )));
    }
    Ok(path)
}

/// Builds a world from project files, validating it through the same commands
/// used for editing.
pub fn world_from_files(files: &Files) -> Result<World, ProjectError> {
    let manifest: Manifest = decode(files, MANIFEST)?;
    if manifest.format > FORMAT_VERSION {
        return Err(ProjectError::Version(manifest.format));
    }
    let mut world = World::empty(manifest.name);
    for path in &manifest.assets {
        let asset: Asset = decode(files, listed(path, "Assets/")?)?;
        world
            .apply(Command::PutAsset {
                asset: Box::new(asset),
            })
            .map_err(invalid)?;
    }
    for path in &manifest.materials {
        let material: Material = decode(files, listed(path, "Assets/")?)?;
        world
            .apply(Command::PutMaterial {
                material: Box::new(material),
            })
            .map_err(invalid)?;
    }
    for (path, bytes) in files.range("Source/".to_owned()..) {
        if !path.starts_with("Source/") {
            break;
        }
        // Binary files below Source/ are preserved but not treated as code.
        if path.ends_with('/') {
            continue;
        }
        if let Ok(text) = std::str::from_utf8(bytes) {
            world
                .apply(Command::PutSource {
                    path: path.clone(),
                    text: text.to_owned(),
                })
                .map_err(invalid)?;
        }
    }
    for path in &manifest.scenes {
        let mut scene: Scene = decode(files, listed(path, "Scenes/")?)?;
        let highest = scene.nodes.keys().map(|id| id.0).max().unwrap_or(0);
        scene.next_node = scene.next_node.max(highest.saturating_add(1));
        world
            .apply(Command::AddScene {
                scene: Box::new(scene),
                index: None,
            })
            .map_err(invalid)?;
    }
    world
        .apply(Command::SetDefaultScene {
            id: manifest.default_scene,
        })
        .map_err(invalid)?;
    Ok(world)
}

/// The files that represent a world.
pub fn files_from_world(world: &World) -> Result<Files, ProjectError> {
    let mut files = Files::new();
    let mut manifest = Manifest {
        format: FORMAT_VERSION,
        engine: env!("CARGO_PKG_VERSION").to_owned(),
        name: world.name.clone(),
        default_scene: world.default_scene(),
        assets: Vec::new(),
        materials: Vec::new(),
        scenes: Vec::new(),
    };
    for a in world.assets() {
        let path = format!("Assets/Models/{}.model", file_stem(&a.name, &a.id.short()));
        files.insert(path.clone(), encode(&path, a)?);
        manifest.assets.push(path);
    }
    for m in world.materials() {
        let path = format!("Assets/Materials/{}.mat", file_stem(&m.name, &m.id.short()));
        files.insert(path.clone(), encode(&path, m)?);
        manifest.materials.push(path);
    }
    for s in world.scenes() {
        let path = format!("Scenes/{}.scene", file_stem(&s.name, &s.id.short()));
        files.insert(path.clone(), encode(&path, s)?);
        manifest.scenes.push(path);
    }
    for (path, text) in world.sources() {
        files.insert(path.to_owned(), text.as_bytes().to_vec());
    }
    files.insert(MANIFEST.to_owned(), encode_manifest(&manifest)?);
    Ok(files)
}

fn encode_manifest(manifest: &Manifest) -> Result<Vec<u8>, ProjectError> {
    serde_json::to_vec_pretty(manifest)
        .map_err(|e| ProjectError::Parse(MANIFEST.to_owned(), e.to_string()))
}

/// Where a world is stored, plus what was last read or written there.
#[derive(Debug)]
pub struct Project {
    root: PathBuf,
    known: HashMap<String, u64>,
}

impl Project {
    /// A handle for saving to `root`: a `*.ult` path gives the binary format,
    /// anything else a folder. Nothing is touched until [`Project::save`].
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            known: HashMap::new(),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn format(&self) -> Format {
        Format::of(&self.root)
    }

    pub fn exists(root: &Path) -> bool {
        match Format::of(root) {
            Format::Binary => root.is_file(),
            Format::Folder => root.join(MANIFEST).is_file(),
        }
    }

    pub fn open(root: impl Into<PathBuf>) -> Result<(Self, World), ProjectError> {
        let mut project = Self::new(root);
        let files = storage::read(&project.root, Some(&MANAGED))?;
        let world = world_from_files(&files)?;
        let manifest: Manifest = decode(&files, MANIFEST)?;
        let sources = world.sources().map(|(path, _)| path.to_owned());
        for path in manifest
            .assets
            .into_iter()
            .chain(manifest.materials)
            .chain(manifest.scenes)
            .chain(sources)
            .chain([MANIFEST.to_owned()])
        {
            if let Some(bytes) = files.get(&path) {
                project.known.insert(path, hash(bytes));
            }
        }
        Ok((project, world))
    }

    /// Saves `world` under a new location, carrying over every file of the
    /// project at `source`. An existing project at `target` is only replaced
    /// with `overwrite`.
    pub fn save_as(
        world: &World,
        source: Option<&Path>,
        target: &Path,
        overwrite: bool,
    ) -> Result<Self, ProjectError> {
        let source = source.filter(|s| *s != target && s.exists());
        if Self::exists(target) && !overwrite && source != Some(target) {
            return Err(ProjectError::Exists(target.display().to_string()));
        }
        let files = match source {
            Some(source) => storage::read(source, None)?,
            None => Files::new(),
        };
        if !files.is_empty() || Format::of(target) == Format::Binary && target.is_file() {
            let mut existing = storage::read(target, None).unwrap_or_default();
            // Unrelated files in a destination folder stay.
            if Format::of(target) == Format::Folder {
                existing.retain(|path, _| files.contains_key(path));
            }
            storage::write(target, &existing, &files)?;
        }
        let mut project = match Self::open(target) {
            Ok((project, _)) => project,
            Err(_) => Self::new(target),
        };
        project.save(world, true)?;
        Ok(project)
    }

    fn conflicts(&self, disk: &Files) -> Vec<String> {
        let mut changed: Vec<String> = self
            .known
            .iter()
            .filter(|(path, known)| disk.get(*path).is_some_and(|b| hash(b) != **known))
            .map(|(path, _)| path.clone())
            .collect();
        changed.sort();
        changed
    }

    /// Files that no longer match what this handle last saw.
    pub fn external_changes(&self) -> Vec<String> {
        storage::read(&self.root, Some(&MANAGED))
            .map(|disk| self.conflicts(&disk))
            .unwrap_or_default()
    }

    /// Writes the project. With `force`, external modifications are overwritten.
    pub fn save(&mut self, world: &World, force: bool) -> Result<(), ProjectError> {
        let files = files_from_world(world)?;
        let disk = storage::read(&self.root, Some(&MANAGED))?;
        if !force {
            let mut conflicts = self.conflicts(&disk);
            // Files never read or written must not be silently replaced.
            conflicts.extend(
                files
                    .iter()
                    .filter(|(path, bytes)| {
                        !self.known.contains_key(*path)
                            && disk.get(*path).is_some_and(|d| d != *bytes)
                    })
                    .map(|(path, _)| path.clone()),
            );
            if !conflicts.is_empty() {
                return Err(ProjectError::ExternallyModified(conflicts));
            }
        }
        let mut updated = disk.clone();
        updated.retain(|path, _| files.contains_key(path) || !self.known.contains_key(path));
        updated.extend(files.iter().map(|(p, b)| (p.clone(), b.clone())));
        storage::write(&self.root, &disk, &updated)?;
        self.known = files.iter().map(|(p, b)| (p.clone(), hash(b))).collect();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::geometry::Geometry;
    use crate::id::NodeId;
    use crate::scene::{Node, NodeKind};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("ue-test-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sample() -> World {
        let mut world = World::new("Demo");
        let scene = world.default_scene().unwrap();
        let asset = Asset::new("ball", Geometry::Sphere { radius: 1.0 });
        let material = Material::preset("gold").unwrap();
        let mut node = Node::new(NodeId(1), "ball", NodeKind::Mesh { asset: asset.id });
        node.material = Some(material.id);
        for command in [
            Command::PutAsset {
                asset: Box::new(asset),
            },
            Command::PutMaterial {
                material: Box::new(material),
            },
            Command::PutNode {
                scene,
                node: Box::new(node),
            },
            Command::PutSource {
                path: "Source/Scripts/spin.lua".into(),
                text: "function update(self, dt) end".into(),
            },
        ] {
            world.apply(command).unwrap();
        }
        world
    }

    #[test]
    fn both_formats_keep_identity_content_and_code() {
        let dir = TempDir::new();
        let world = sample();
        for root in [dir.0.join("folder"), dir.0.join("packed.ult")] {
            Project::new(&root).save(&world, false).unwrap();
            let (_, loaded) = Project::open(&root).unwrap();
            assert_eq!(loaded.default_scene(), world.default_scene());
            assert_eq!(
                loaded.scenes().collect::<Vec<_>>(),
                world.scenes().collect::<Vec<_>>()
            );
            assert_eq!(
                loaded.sources().collect::<Vec<_>>(),
                world.sources().collect::<Vec<_>>()
            );
        }
        assert!(dir.0.join("packed.ult").is_file());
        // Converting is just copying the files across formats.
        let packed = storage::read(&dir.0.join("packed.ult"), None).unwrap();
        let folder = storage::read(&dir.0.join("folder"), None).unwrap();
        assert_eq!(packed, folder);
    }

    #[test]
    fn external_edits_are_not_silently_overwritten() {
        let dir = TempDir::new();
        let world = sample();
        for root in [dir.0.join("folder"), dir.0.join("packed.ult")] {
            let mut project = Project::new(&root);
            project.save(&world, false).unwrap();
            let old = storage::read(&root, None).unwrap();
            let mut edited = old.clone();
            edited.insert("Source/Scripts/spin.lua".into(), b"-- mine".to_vec());
            storage::write(&root, &old, &edited).unwrap();
            assert!(matches!(
                project.save(&world, false),
                Err(ProjectError::ExternallyModified(_))
            ));
            project.save(&world, true).unwrap();
            // A handle that never loaded the project is refused too.
            assert!(
                Project::new(&root)
                    .save(&World::new("Other"), false)
                    .is_err()
            );
        }
    }

    #[test]
    fn removed_resources_are_deleted_but_foreign_files_stay() {
        let dir = TempDir::new();
        for root in [dir.0.join("folder"), dir.0.join("packed.ult")] {
            let mut world = sample();
            let mut project = Project::new(&root);
            project.save(&world, false).unwrap();
            let old = storage::read(&root, None).unwrap();
            let mut with_notes = old.clone();
            with_notes.insert("Assets/notes.txt".into(), b"mine".to_vec());
            storage::write(&root, &old, &with_notes).unwrap();
            let scene = world.default_scene().unwrap();
            world
                .apply(Command::RemoveNode {
                    scene,
                    id: NodeId(1),
                })
                .unwrap();
            let asset = world.assets().next().unwrap().id;
            world.apply(Command::RemoveAsset { id: asset }).unwrap();
            project.save(&world, false).unwrap();
            let now = storage::read(&root, None).unwrap();
            assert!(!now.keys().any(|k| k.ends_with(".model")));
            assert_eq!(now["Assets/notes.txt"], b"mine");
        }
    }

    #[test]
    fn save_as_keeps_extra_files_and_guards_other_projects() {
        let dir = TempDir::new();
        let world = sample();
        let first = dir.0.join("first.ult");
        Project::new(&first).save(&world, false).unwrap();
        let old = storage::read(&first, None).unwrap();
        let mut extra = old.clone();
        extra.insert("Assets/Textures/wood.png".into(), b"png".to_vec());
        storage::write(&first, &old, &extra).unwrap();

        for target in [dir.0.join("copy.ult"), dir.0.join("copy")] {
            Project::save_as(&world, Some(&first), &target, false).unwrap();
            let files = storage::read(&target, None).unwrap();
            assert_eq!(files["Assets/Textures/wood.png"], b"png");
        }
        let other = World::new("Other");
        assert!(matches!(
            Project::save_as(&other, None, &first, false),
            Err(ProjectError::Exists(_))
        ));
        Project::save_as(&other, None, &first, true).unwrap();
        let files = storage::read(&first, None).unwrap();
        assert!(!files.contains_key("Assets/Textures/wood.png"));
        assert!(!files.keys().any(|k| k.ends_with(".model")));
    }

    #[test]
    fn manifest_paths_cannot_escape_the_project() {
        for bad in ["../secret", "Assets/../../secret", "/etc/passwd", "Other/x"] {
            assert!(listed(bad, "Assets/").is_err(), "{bad}");
        }
        assert!(listed("Scenes/main.scene", "Scenes/").is_ok());
    }
}
