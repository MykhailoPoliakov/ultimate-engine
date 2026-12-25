//! A project is an ordinary directory:
//!
//! ```text
//! project.engine          manifest
//! Scenes/*.scene
//! Assets/Models/*.model
//! Assets/Materials/*.mat
//! ```
//!
//! Saving is atomic per file, refuses to overwrite files changed by someone
//! else, and only deletes files this project wrote earlier.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Component, Path, PathBuf};
use std::{fs, io};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::command::Command;
use crate::id::SceneId;
use crate::material::Material;
use crate::scene::Scene;
use crate::world::{Asset, World};

pub const FORMAT_VERSION: u32 = 1;
pub const MANIFEST: &str = "project.engine";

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
    Io(PathBuf, io::Error),
    Parse(PathBuf, String),
    Version(u32),
    UnsafePath(String),
    Invalid(String),
    /// Files changed on disk since they were loaded.
    ExternallyModified(Vec<String>),
}

impl fmt::Display for ProjectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(path, e) => write!(f, "{}: {e}", path.display()),
            Self::Parse(path, e) => write!(f, "{}: {e}", path.display()),
            Self::Version(v) => write!(
                f,
                "project format {v} is newer than supported {FORMAT_VERSION}"
            ),
            Self::UnsafePath(p) => write!(f, "unsafe path in manifest: {p}"),
            Self::Invalid(e) => write!(f, "invalid project: {e}"),
            Self::ExternallyModified(files) => {
                write!(f, "changed on disk since loading: {}", files.join(", "))
            }
        }
    }
}

impl std::error::Error for ProjectError {}

/// Where a world lives on disk, plus what was last read or written there.
#[derive(Debug)]
pub struct Project {
    root: PathBuf,
    files: HashMap<String, u64>,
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

/// Only plain relative paths below the resource folders are accepted.
fn check_relative(path: &str) -> Result<(), ProjectError> {
    let p = Path::new(path);
    let plain = p.components().all(|c| matches!(c, Component::Normal(_)));
    let inside = p.starts_with("Assets") || p.starts_with("Scenes");
    if plain && inside && !path.contains('\\') && !path.contains(':') {
        Ok(())
    } else {
        Err(ProjectError::UnsafePath(path.to_owned()))
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), ProjectError> {
    let fail = |e| ProjectError::Io(path.to_owned(), e);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(fail)?;
    }
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(format!(".tmp-{}", std::process::id()));
    let temporary = PathBuf::from(temporary);
    fs::write(&temporary, bytes).map_err(fail)?;
    fs::rename(&temporary, path).map_err(|e| {
        let _ = fs::remove_file(&temporary);
        fail(e)
    })
}

fn encode<T: Serialize + DeserializeOwned>(path: &str, value: &T) -> Result<Vec<u8>, ProjectError> {
    let parse = |e: serde_json::Error| ProjectError::Parse(PathBuf::from(path), e.to_string());
    let bytes = serde_json::to_vec_pretty(value).map_err(parse)?;
    // Never write something that could not be read back.
    serde_json::from_slice::<T>(&bytes).map_err(parse)?;
    Ok(bytes)
}

impl Project {
    /// A handle for saving to `root`. Nothing is touched until [`Project::save`].
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            files: HashMap::new(),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn exists(root: &Path) -> bool {
        root.join(MANIFEST).is_file()
    }

    pub fn open(root: impl Into<PathBuf>) -> Result<(Self, World), ProjectError> {
        let mut project = Self::new(root);
        let manifest: Manifest = project.read(MANIFEST)?;
        if manifest.format > FORMAT_VERSION {
            return Err(ProjectError::Version(manifest.format));
        }
        let invalid = |e: crate::command::EditError| ProjectError::Invalid(e.to_string());
        let mut world = World::empty(manifest.name);
        for path in &manifest.assets {
            check_relative(path)?;
            let asset: Asset = project.read(path)?;
            world
                .apply(Command::PutAsset {
                    asset: Box::new(asset),
                })
                .map_err(invalid)?;
        }
        for path in &manifest.materials {
            check_relative(path)?;
            let material: Material = project.read(path)?;
            world
                .apply(Command::PutMaterial {
                    material: Box::new(material),
                })
                .map_err(invalid)?;
        }
        for path in &manifest.scenes {
            check_relative(path)?;
            let mut scene: Scene = project.read(path)?;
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
        Ok((project, world))
    }

    fn read<T: DeserializeOwned>(&mut self, relative: &str) -> Result<T, ProjectError> {
        let path = self.root.join(relative);
        let bytes = fs::read(&path).map_err(|e| ProjectError::Io(path.clone(), e))?;
        let value =
            serde_json::from_slice(&bytes).map_err(|e| ProjectError::Parse(path, e.to_string()))?;
        self.files.insert(relative.to_owned(), hash(&bytes));
        Ok(value)
    }

    fn render(world: &World) -> Result<BTreeMap<String, Vec<u8>>, ProjectError> {
        let mut files = BTreeMap::new();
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
        let manifest = serde_json::to_vec_pretty(&manifest)
            .map_err(|e| ProjectError::Parse(MANIFEST.into(), e.to_string()))?;
        files.insert(MANIFEST.to_owned(), manifest);
        Ok(files)
    }

    /// Files on disk that no longer match what this handle last saw.
    pub fn external_changes(&self) -> Vec<String> {
        let mut changed: Vec<String> = self
            .files
            .iter()
            .filter(|(path, known)| {
                fs::read(self.root.join(path)).is_ok_and(|b| hash(&b) != **known)
            })
            .map(|(path, _)| path.clone())
            .collect();
        changed.sort();
        changed
    }

    /// Writes the project. With `force`, external modifications are overwritten.
    pub fn save(&mut self, world: &World, force: bool) -> Result<(), ProjectError> {
        let files = Self::render(world)?;
        if !force {
            let mut conflicts = self.external_changes();
            // Files we never read or wrote must not be silently replaced.
            conflicts.extend(
                files
                    .iter()
                    .filter(|(path, bytes)| {
                        !self.files.contains_key(*path)
                            && fs::read(self.root.join(path)).is_ok_and(|b| b != **bytes)
                    })
                    .map(|(path, _)| path.clone()),
            );
            if !conflicts.is_empty() {
                return Err(ProjectError::ExternallyModified(conflicts));
            }
        }
        // The manifest goes last so it never refers to files not yet written.
        let ordered = files
            .iter()
            .filter(|(p, _)| *p != MANIFEST)
            .chain(files.get_key_value(MANIFEST));
        for (path, bytes) in ordered {
            let full = self.root.join(path);
            if fs::read(&full).is_ok_and(|current| current == *bytes) {
                continue;
            }
            write_atomic(&full, bytes)?;
        }
        for old in self.files.keys().filter(|p| !files.contains_key(*p)) {
            let full = self.root.join(old);
            match fs::remove_file(&full) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    return Err(ProjectError::Io(full, e));
                }
                _ => {}
            }
        }
        self.files = files.iter().map(|(p, b)| (p.clone(), hash(b))).collect();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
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
        ] {
            world.apply(command).unwrap();
        }
        world
    }

    #[test]
    fn save_then_open_keeps_identity_and_content() {
        let dir = TempDir::new();
        let world = sample();
        Project::new(&dir.0).save(&world, false).unwrap();
        let (_, loaded) = Project::open(&dir.0).unwrap();
        assert_eq!(loaded.default_scene(), world.default_scene());
        assert_eq!(
            loaded.scenes().collect::<Vec<_>>(),
            world.scenes().collect::<Vec<_>>()
        );
        assert_eq!(
            loaded.assets().next().unwrap().id,
            world.assets().next().unwrap().id
        );
    }

    #[test]
    fn external_edits_are_not_silently_overwritten() {
        let dir = TempDir::new();
        let world = sample();
        let mut project = Project::new(&dir.0);
        project.save(&world, false).unwrap();
        fs::write(dir.0.join(MANIFEST), "{}").unwrap();
        assert!(matches!(
            project.save(&world, false),
            Err(ProjectError::ExternallyModified(_))
        ));
        project.save(&world, true).unwrap();
        // A second handle that never loaded the project is refused too.
        let mut other = World::new("Other");
        other.name = "Other".into();
        assert!(Project::new(&dir.0).save(&other, false).is_err());
    }

    #[test]
    fn removed_resources_are_deleted_but_foreign_files_stay() {
        let dir = TempDir::new();
        let mut world = sample();
        let mut project = Project::new(&dir.0);
        project.save(&world, false).unwrap();
        fs::write(dir.0.join("Assets/notes.txt"), "mine").unwrap();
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
        assert_eq!(
            fs::read_dir(dir.0.join("Assets/Models")).unwrap().count(),
            0
        );
        assert!(dir.0.join("Assets/notes.txt").exists());
    }

    #[test]
    fn manifest_paths_cannot_escape_the_project() {
        for bad in [
            "../secret",
            "Assets/../../secret",
            "/etc/passwd",
            "C:/Windows/x",
            "Other/x",
            "Assets\\..\\x",
        ] {
            assert!(check_relative(bad).is_err(), "{bad}");
        }
        assert!(check_relative("Scenes/main.scene").is_ok());
    }
}
