//! `ult` commands that run the engine on a project.

use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};

use ultimate_engine_ai::mcp::Server;
use ultimate_engine_ai::{DEFAULT_SAMPLES, OpenAiCompatible, Preview, Sequence, Shot, ask};
use ultimate_engine_collab::{Remote, identity, is_url};
use ultimate_engine_core::Project;
use ultimate_engine_core::interchange::{self, ModelFormat};
use ultimate_engine_render::{RenderMode, Tonemap, TraceSettings, View, animated_png, hdr_file};
use ultimate_engine_script::Session;

/// Options written as `--name value`; `-o` is short for `--out`.
#[derive(Default)]
pub struct Options {
    pub words: Vec<String>,
    named: Vec<(String, String)>,
}

impl Options {
    pub fn parse(args: &[String]) -> Result<Self, String> {
        let mut words = Vec::new();
        let mut named = Vec::new();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let name = match arg.as_str() {
                "-o" => Some("out"),
                a => a.strip_prefix("--"),
            };
            match name {
                Some(name) => {
                    let value = args.next().ok_or_else(|| format!("{arg} needs a value"))?;
                    named.push((name.to_owned(), value.clone()));
                }
                None => words.push(arg.clone()),
            }
        }
        Ok(Self { words, named })
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.named
            .iter()
            .rev()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    fn check(&self, known: &[&str]) -> Result<(), String> {
        // Every command can join a team instead of opening a file.
        match self
            .named
            .iter()
            .find(|(n, _)| !known.contains(&n.as_str()) && !["key", "as"].contains(&n.as_str()))
        {
            Some((name, _)) => Err(format!("unknown option --{name}")),
            None => Ok(()),
        }
    }
}

/// Where the project being worked on lives.
enum Home {
    File(Project),
    Team(Box<Remote>),
}

struct Opened {
    home: Home,
    session: Session,
}

/// Opens a project file or folder, or joins the team server at a `ws://` URL.
fn open(path: &str, options: &Options) -> Result<Opened, String> {
    let (home, world) = if is_url(path) {
        let (name, key) = identity(options.get("as"), options.get("key"))?;
        let (remote, world) = Remote::join(path, &name, &key)?;
        (Home::Team(Box::new(remote)), world)
    } else {
        let (project, world) = Project::open(path).map_err(|e| e.to_string())?;
        (Home::File(project), world)
    };
    let mut session = Session::new(world);
    if let Some(name) = options.get("scene") {
        session.scene = session
            .world
            .scene_named(name)
            .ok_or_else(|| format!("no scene '{name}'"))?
            .id;
    }
    Ok(Opened { home, session })
}

impl Opened {
    fn save_if_changed(&mut self) -> Result<(), String> {
        if self.session.history.changes() == 0 {
            return Ok(());
        }
        match &mut self.home {
            Home::File(project) => project
                .save(&self.session.world, false)
                .map_err(|e| e.to_string()),
            Home::Team(remote) => remote.commit(&mut self.session.world),
        }
    }
}

/// Runs a script on a project and saves the result.
pub fn run_script(path: &str, script: &str, options: &Options) -> Result<String, String> {
    let mut opened = open(path, options)?;
    let report = opened.session.run(script).map_err(|e| e.to_string())?;
    opened.save_if_changed()?;
    Ok(report.text())
}

fn number<T: std::str::FromStr>(options: &Options, name: &str, default: T) -> Result<T, String> {
    options.get(name).map_or(Ok(default), |v| {
        v.parse()
            .map_err(|_| format!("--{name} needs a number, not '{v}'"))
    })
}

fn switch(options: &Options, name: &str, default: bool) -> Result<bool, String> {
    match options.get(name) {
        None => Ok(default),
        Some("on" | "yes" | "true" | "1") => Ok(true),
        Some("off" | "no" | "false" | "0") => Ok(false),
        Some(other) => Err(format!("--{name} is on or off, not '{other}'")),
    }
}

/// `960` (4:3) or `1920x1080`.
fn size(options: &Options) -> Result<(u32, u32), String> {
    let text = options.get("size").unwrap_or("960");
    let parse = |v: &str| {
        v.parse::<u32>()
            .map_err(|_| format!("--size is a width or WIDTHxHEIGHT, not '{text}'"))
    };
    match text.split_once('x') {
        Some((w, h)) => Ok((parse(w)?, parse(h)?)),
        None => parse(text).map(|w| (w, w * 3 / 4)),
    }
}

/// Still pictures and animations, rasterised or path traced.
fn render(session: &Session, options: &Options) -> Result<String, String> {
    let mode_name = options.get("mode").unwrap_or("shaded");
    let traced = matches!(mode_name, "path" | "traced" | "render");
    let physics = mode_name == "physics";
    let mode = if traced || physics {
        RenderMode::Shaded
    } else {
        RenderMode::parse(mode_name)
            .ok_or("--mode is shaded, path, ids, wire, normals or physics")?
    };
    let trace = if traced {
        let defaults = TraceSettings::default();
        let tonemap = options.get("tonemap").map_or(Ok(defaults.tonemap), |t| {
            Tonemap::parse(t).ok_or("--tonemap is aces, agx or linear")
        })?;
        let settings = TraceSettings {
            bounces: number(options, "bounces", defaults.bounces)?,
            denoise: switch(options, "denoise", defaults.denoise)?,
            exposure: number(options, "exposure", defaults.exposure)?,
            tonemap,
            bloom: number(options, "bloom", defaults.bloom)?,
            clamp: number(options, "clamp", defaults.clamp)?,
            caustics: switch(options, "caustics", defaults.caustics)?,
            ..defaults
        };
        Some((number(options, "samples", DEFAULT_SAMPLES)?, settings))
    } else {
        None
    };
    let (width, height) = size(options)?;
    // Traced pictures use the scene's own camera when there is one.
    let has_camera = View::scene_camera(session.current_scene()).is_some();
    let from = options.get("from").unwrap_or(if traced && has_camera {
        "camera"
    } else {
        "iso"
    });
    let shot = Shot {
        from: from.to_owned(),
        mode,
        target: options.get("target").map(str::to_owned),
        width,
        height,
        time: options
            .get("time")
            .map(|_| number(options, "time", 0.0))
            .transpose()?,
        trace,
        sim: options
            .get("sim")
            .map(|_| number(options, "sim", 0.0))
            .transpose()?,
        physics,
    };
    let out = options.get("out").unwrap_or("render.png");
    let extension = Path::new(out)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    let started = std::time::Instant::now();
    let mut preview = Preview::default();
    let frames: u32 = number(options, "frames", 1)?;
    let detail = match shot.trace {
        Some((samples, _)) => format!("{width}x{height}, {samples} samples"),
        None => format!("{width}x{height}"),
    };

    let (bytes, legend) = if frames > 1 {
        if !matches!(extension.as_deref(), Some("png" | "apng")) {
            return Err("animations are written as animated .png files".into());
        }
        let sequence = Sequence {
            frames: frames.min(10_000),
            fps: number(options, "fps", 24)?,
            orbit: number(options, "orbit", 0.0)?,
            shutter: number(options, "blur", 0.0)?,
        };
        let images = preview.sequence(session, &shot, sequence, |done| {
            eprint!("\rframe {done}/{}", sequence.frames);
        })?;
        eprintln!();
        (animated_png(&images, sequence.fps)?, String::new())
    } else {
        for name in ["orbit", "blur", "fps"] {
            if options.get(name).is_some() {
                return Err(format!("--{name} needs --frames"));
            }
        }
        let (image, legend) = preview.capture(session, &shot)?;
        let bytes = match extension.as_deref() {
            Some("hdr") if traced => hdr_file(width, height, &preview.hdr()?),
            Some("hdr") => return Err(".hdr needs --mode path".into()),
            _ => image.png()?,
        };
        (bytes, legend)
    };
    std::fs::write(out, bytes).map_err(|e| format!("{out}: {e}"))?;
    let seconds = started.elapsed().as_secs_f32();
    let frames = if frames > 1 {
        format!("{frames} frames, ")
    } else {
        String::new()
    };
    Ok(
        format!("wrote {out} ({frames}{detail}, {seconds:.1}s)\n{legend}")
            .trim_end()
            .to_owned(),
    )
}

/// Joins words back into one statement, quoting those with spaces.
pub fn statement(words: &[String]) -> String {
    words
        .iter()
        .map(|w| {
            if !w.contains(char::is_whitespace) {
                w.clone()
            } else if let Some((key, value)) = w.split_once('=') {
                format!("{key}=\"{value}\"")
            } else {
                format!("\"{w}\"")
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Returns `None` when `command` is not an engine command.
pub fn command(command: &str, args: &[String]) -> Option<Result<String, String>> {
    let known = [
        "run", "do", "sim", "render", "play", "ask", "mcp", "export", "import",
    ];
    known.contains(&command).then(|| execute(command, args))
}

fn execute(command: &str, args: &[String]) -> Result<String, String> {
    let options = Options::parse(args)?;
    let word = |i: usize, what: &str| {
        options
            .words
            .get(i)
            .map(String::as_str)
            .ok_or_else(|| format!("{command}: missing {what}"))
    };
    match command {
        "run" => {
            options.check(&["scene"])?;
            let file = word(1, "script file (or - for stdin)")?;
            let script = if file == "-" {
                let mut text = String::new();
                std::io::stdin()
                    .read_to_string(&mut text)
                    .map_err(|e| e.to_string())?;
                text.trim_start_matches('\u{feff}').to_owned()
            } else {
                std::fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?
            };
            run_script(word(0, "project")?, &script, &options)
        }
        "do" | "sim" => {
            options.check(&["scene"])?;
            let path = word(0, "project")?;
            let mut words = options.words[1..].to_vec();
            if command == "sim" {
                words.insert(0, "sim".into());
            }
            run_script(path, &statement(&words), &options)
        }
        "render" => {
            options.check(&[
                "scene", "out", "from", "mode", "size", "target", "time", "samples", "bounces",
                "denoise", "exposure", "tonemap", "bloom", "clamp", "caustics", "frames", "fps",
                "orbit", "blur", "sim",
            ])?;
            let opened = open(word(0, "project")?, &options)?;
            render(&opened.session, &options)
        }
        "export" => {
            options.check(&["scene"])?;
            let opened = open(word(0, "project")?, &options)?;
            let out = Path::new(word(1, "output file (.glb or .obj)")?);
            let format = ModelFormat::of(out).ok_or("export writes .glb or .obj")?;
            let session = &opened.session;
            let bytes = interchange::export(&session.world, session.current_scene(), format)?;
            std::fs::write(out, bytes).map_err(|e| format!("{}: {e}", out.display()))?;
            Ok(format!("wrote {}", out.display()))
        }
        "import" => {
            options.check(&["scene"])?;
            let mut opened = open(word(0, "project")?, &options)?;
            let file = Path::new(word(1, "model file (.glb or .obj)")?);
            let format = ModelFormat::of(file).ok_or("import reads .glb or .obj")?;
            let bytes = std::fs::read(file).map_err(|e| format!("{}: {e}", file.display()))?;
            let name = file.file_stem().and_then(|n| n.to_str()).unwrap_or("model");
            let session = &mut opened.session;
            let (import, root) =
                interchange::import(&session.world, session.scene, name, format, &bytes)?;
            session
                .history
                .execute(&mut session.world, "import", import)
                .map_err(|e| e.to_string())?;
            let parts = session.current_scene().subtree(root).len() - 1;
            let name = session
                .current_scene()
                .get(root)
                .map_or_else(String::new, |n| n.name.clone());
            opened.save_if_changed()?;
            Ok(format!("imported {name} ({parts} nodes)"))
        }
        "play" => {
            options.check(&["scene"])?;
            let opened = open(word(0, "project")?, &options)?;
            ultimate_engine_player::run(opened.session.world.clone(), opened.session.scene)?;
            Ok(String::new())
        }
        "ask" => {
            options.check(&["scene"])?;
            let mut opened = open(word(0, "project")?, &options)?;
            let request = options.words[1..].join(" ");
            if request.is_empty() {
                return Err("ask: what should be built?".into());
            }
            let provider = OpenAiCompatible::from_env()?;
            let answer = ask(&provider, &mut opened.session, &request)?;
            opened.save_if_changed()?;
            Ok(answer)
        }
        "mcp" => {
            options.check(&["root"])?;
            let root = match options.get("root") {
                Some(root) => PathBuf::from(root),
                None => std::env::current_dir().map_err(|e| e.to_string())?,
            };
            let mut server = Server::new(&root);
            if let Some(path) = options.words.first() {
                if is_url(path) {
                    let (name, key) = identity(options.get("as"), options.get("key"))?;
                    let name = match options.get("as") {
                        Some(_) => name,
                        None => format!("{name}'s AI"),
                    };
                    server.join(path, &name, &key)?;
                } else {
                    // A project named on the command line may live anywhere.
                    server.open(root.join(Path::new(path)))?;
                }
            }
            server
                .serve(BufReader::new(std::io::stdin()), std::io::stdout().lock())
                .map_err(|e| e.to_string())?;
            Ok(String::new())
        }
        _ => unreachable!("listed in command()"),
    }
}
