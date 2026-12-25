//! The `ult` command line tool.

pub mod engine;
pub mod shell;

use std::path::{Path, PathBuf};

use ultimate_engine_core::storage::{self, Files, Format};
use ultimate_engine_core::{Project, World};

/// Creates an empty project; `*.ult` paths give the binary format.
pub fn new_project(path: &Path) -> Result<String, String> {
    if Project::exists(path) {
        return Err(format!("{} already exists", path.display()));
    }
    let name = path
        .file_stem()
        .and_then(|n| n.to_str())
        .unwrap_or("untitled");
    Project::new(path)
        .save(&World::new(name), false)
        .map_err(|e| e.to_string())?;
    Ok(format!("created {}", path.display()))
}

/// Copies every file of a project into the other format.
pub fn convert(from: &Path, to: Option<PathBuf>, force: bool) -> Result<String, String> {
    if !Project::exists(from) {
        return Err(format!("no project at {}", from.display()));
    }
    let source = Format::of(from);
    let to = to.unwrap_or_else(|| match source {
        Format::Folder => {
            let name = from
                .canonicalize()
                .ok()
                .and_then(|p| p.file_name().map(PathBuf::from))
                .unwrap_or_else(|| PathBuf::from("project"));
            name.with_extension(storage::EXTENSION)
        }
        Format::Binary => from.with_extension(""),
    });
    let target = match source {
        Format::Folder => Format::Binary,
        Format::Binary => Format::Folder,
    };
    let occupied = to.is_file() || to.read_dir().is_ok_and(|mut d| d.next().is_some());
    if occupied && !force {
        return Err(format!("{} is not empty, use -f", to.display()));
    }
    if to.exists() && Format::of(&to) != target {
        return Err(format!("{} is the wrong kind of path", to.display()));
    }
    if target == Format::Binary
        && !to
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case(storage::EXTENSION))
    {
        return Err("a packed project must be named *.ult".into());
    }
    let files = storage::read(from, None).map_err(|e| e.to_string())?;
    // Unrelated files already in the destination folder are left alone.
    let existing: Files = storage::read(&to, None)
        .unwrap_or_default()
        .into_iter()
        .filter(|(path, _)| files.contains_key(path))
        .collect();
    storage::write(&to, &existing, &files).map_err(|e| e.to_string())?;
    Ok(format!("wrote {} ({} files)", to.display(), files.len()))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::shell::Shell;
    use ultimate_engine_core::{Asset, Command, Geometry, Node, NodeId, NodeKind, Project};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir()
                .join(format!("ult-test-{}", ultimate_engine_core::SceneId::new()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sample(path: &Path) {
        let mut world = World::new("demo");
        let scene = world.default_scene().unwrap();
        let asset = Asset::new("ball", Geometry::Sphere { radius: 1.0 });
        let kind = NodeKind::Mesh { asset: asset.id };
        world
            .apply(Command::PutAsset {
                asset: Box::new(asset),
            })
            .unwrap();
        for (id, name, parent) in [(1, "table", None), (2, "cup", Some(NodeId(1)))] {
            let mut node = Node::new(NodeId(id), name, kind.clone());
            node.parent = parent;
            world
                .apply(Command::PutNode {
                    scene,
                    node: Box::new(node),
                })
                .unwrap();
        }
        Project::new(path).save(&world, false).unwrap();
    }

    fn scene_file(shell: &mut Shell) -> String {
        shell.run("ls /Scenes").unwrap()
    }

    #[test]
    fn browsing_reaches_files_and_scene_nodes_in_both_formats() {
        let dir = TempDir::new();
        for name in ["folder", "packed.ult"] {
            let root = dir.0.join(name);
            sample(&root);
            let mut shell = Shell::open(&root).unwrap();
            let listing = shell.run("ls").unwrap();
            assert!(listing.contains("Scenes/"), "{listing}");
            let scene = scene_file(&mut shell);
            shell.run(&format!("cd Scenes/{scene}")).unwrap();
            assert_eq!(shell.run("ls").unwrap(), "table/");
            assert_eq!(shell.run("ls table").unwrap(), "cup");
            assert!(shell.run("cat table/cup").unwrap().contains("\"sphere\""));
            shell.run("cd table").unwrap();
            shell.run("mkdir group").unwrap();
            shell.run("mv cup group").unwrap();
            shell.run("cp group /Scenes/").unwrap_err();
            shell.run("cp group copy").unwrap();
            assert_eq!(shell.run("ls").unwrap(), "group/\ncopy/");
            assert!(shell.run("rm group").is_err());
            shell.run("rm -r group").unwrap();
            assert_eq!(shell.run("ls copy").unwrap(), "cup");
            shell.run("cd /").unwrap();
            assert!(shell.run("tree").unwrap().contains("cup"));
        }
    }

    #[test]
    fn files_are_editable_and_breaking_changes_are_refused() {
        let dir = TempDir::new();
        let root = dir.0.join("p.ult");
        sample(&root);
        let mut shell = Shell::open(&root).unwrap();
        shell.run("mkdir Source/Scripts").unwrap_err();
        shell.run("write Source/Scripts/a.lua 'x = 1'").unwrap();
        shell
            .run("cp Source/Scripts/a.lua Source/Scripts/b.lua")
            .unwrap();
        assert_eq!(shell.run("grep x Source").unwrap().lines().count(), 2);
        let model = shell.run("ls Assets/Models").unwrap();
        let error = shell.run(&format!("rm Assets/Models/{model}")).unwrap_err();
        assert!(error.contains("refused"), "{error}");
        let scene = scene_file(&mut shell);
        shell
            .run(&format!("cp Scenes/{scene} Scenes/level2.scene"))
            .unwrap();
        let (_, world) = Project::open(&root).unwrap();
        assert!(world.scene_named("level2").is_some());
        assert_eq!(world.scenes().count(), 2);
        shell.run(&format!("rm Scenes/{scene}")).unwrap();
        assert_eq!(Project::open(&root).unwrap().1.scenes().count(), 1);
    }

    #[test]
    fn converting_between_formats_is_lossless() {
        let dir = TempDir::new();
        let folder = dir.0.join("game");
        sample(&folder);
        fs::create_dir_all(folder.join("Assets/Audio")).unwrap();
        fs::write(folder.join("Assets/Audio/beep.wav"), [0u8, 1, 2, 255]).unwrap();
        let packed = dir.0.join("game.ult");
        convert(&folder, Some(packed.clone()), false).unwrap();
        let back = dir.0.join("back");
        convert(&packed, Some(back.clone()), false).unwrap();
        assert_eq!(
            storage::read(&folder, None).unwrap(),
            storage::read(&back, None).unwrap()
        );
        assert!(convert(&folder, Some(packed), false).is_err());
    }
}
