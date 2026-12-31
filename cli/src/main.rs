use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use ultimate_engine_cli::shell::{self, Shell};
use ultimate_engine_core::Project;

const USAGE: &str = "\
ult <command> ...

  new <project>                 create a project (name it *.ult for one file)
  cd <project>                  open a shell inside it (also: ult <project>)
  <cmd> <project> [args]        one shell command, e.g. ult ls game.ult Scenes
  pack <folder> [file.ult]      folder -> single file
  unpack <file.ult> [folder]    single file -> folder

  do <project> <statement>      one scene statement, e.g. ult do g.ult table t
  run <project> <file.ues|->    run a script file
  render <project> [-o x.png] [--from iso] [--mode ids] [--size 960] [--time 1.5]
         [--sim 2] [--mode physics]     after physics has run; show colliders
  render <project> --mode path [--samples 128] [--size 1920x1080] [-o x.png|x.hdr]
         [--tonemap agx] [--exposure 0] [--bloom 0.3] [--caustics on] [--denoise off]
         [--frames 48 --fps 24 --orbit 360 --blur 0.5]   animated PNG
  sim <project> [plan]          play headless, e.g. ult sim g.ult 2:right
  play <project>                play in a window
  export <project> <out.glb|obj> for Blender, Unreal and others
  import <project> <model.glb|obj>
  ask <project> <request>       let an AI model build it (see UE_AI_* variables)
  mcp [project]                 serve AI agents over the Model Context Protocol
  help

team work (one project, many people; see README):
  serve <project> [--port 7878] [--bind 0.0.0.0] [--key K]
  user <project> add <name> [--view] | remove <name> | list
  do|run|render|sim|export|import|ask|mcp also take ws://host instead of a
  project, with --key K (or UE_TEAM_KEY) and --as name";

fn repl(path: &Path) -> Result<(), String> {
    let mut shell = Shell::open(path)?;
    let input = std::io::stdin();
    let interactive = input.is_terminal();
    if interactive {
        println!("inside {} - type help, or exit", path.display());
    }
    loop {
        if interactive {
            print!("{}", shell.prompt());
            std::io::stdout().flush().map_err(|e| e.to_string())?;
        }
        let mut line = String::new();
        if input
            .lock()
            .read_line(&mut line)
            .map_err(|e| e.to_string())?
            == 0
        {
            return Ok(());
        }
        let line = line.trim().trim_start_matches('\u{feff}');
        if matches!(line, "exit" | "quit") {
            return Ok(());
        }
        match shell.run(line) {
            Ok(out) if out.is_empty() => {}
            Ok(out) => println!("{out}"),
            Err(error) => println!("error: {error}"),
        }
    }
}

fn run(args: &[String]) -> Result<(), String> {
    let Some((command, rest)) = args.split_first() else {
        println!("{USAGE}");
        return Ok(());
    };
    let force = rest.iter().any(|a| a == "-f");
    let paths: Vec<&String> = rest.iter().filter(|a| *a != "-f").collect();
    let path = |i: usize| {
        paths
            .get(i)
            .map(|p| PathBuf::from(p.as_str()))
            .ok_or_else(|| format!("{command}: missing path\n{USAGE}"))
    };
    match command.as_str() {
        "help" | "-h" | "--help" => println!("{USAGE}\n\nshell commands:\n{}", shell::HELP),
        "serve" | "user" => ultimate_engine_collab::server::run_command(args)?,
        "new" => println!("{}", ultimate_engine_cli::new_project(&path(0)?)?),
        "cd" | "shell" => repl(&path(0)?)?,
        "pack" | "unpack" => println!(
            "{}",
            ultimate_engine_cli::convert(&path(0)?, path(1).ok(), force)?
        ),
        other => {
            if let Some(result) = ultimate_engine_cli::engine::command(other, rest) {
                let out = result?;
                if !out.is_empty() {
                    println!("{out}");
                }
                return Ok(());
            }
            // Commands win over folders of the same name, such as `render`.
            if rest.is_empty() && Project::exists(Path::new(other)) {
                return repl(Path::new(other));
            }
            let (project, rest) = rest
                .split_first()
                .ok_or_else(|| format!("unknown command '{command}'\n{USAGE}"))?;
            if ultimate_engine_collab::is_url(project) {
                return Err(format!(
                    "'{command}' needs a local project; on a team server use `ult do {project} {command}`"
                ));
            }
            let mut words = vec![command.clone()];
            words.extend_from_slice(rest);
            let out = Shell::open(project)?.execute(&words)?;
            if !out.is_empty() {
                println!("{out}");
            }
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}
