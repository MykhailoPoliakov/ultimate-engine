//! Sandboxed Lua behaviors. A script defines `update(self, dt)` (and optionally
//! `start(self)`); `self` carries the node's local transform. There is no file,
//! OS or module access, and runaway loops and allocations are stopped.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use glam::Vec3;
use mlua::{HookTriggers, Lua, LuaOptions, StdLib, Table, VmState};
use ultimate_engine_core::Transform;

use crate::Input;

const MEMORY_LIMIT: usize = 32 * 1024 * 1024;
/// Hook calls allowed per script invocation, 10k instructions each.
const BUDGET: u32 = 200;

/// Requests a script makes of the game.
#[derive(Debug, PartialEq)]
pub enum Effect {
    Log(String),
    AddScore(i64),
    Win,
}

pub struct Context<'a> {
    pub input: &'a Input,
    pub time: f32,
    pub score: i64,
    /// World positions by node name, for `find`.
    pub positions: &'a [(String, Vec3)],
}

pub struct Scripts {
    lua: Lua,
    spent: Rc<Cell<u32>>,
    effects: Rc<RefCell<Vec<Effect>>>,
    environments: Vec<Table>,
}

fn message(error: mlua::Error) -> String {
    error
        .to_string()
        .lines()
        .take(3)
        .collect::<Vec<_>>()
        .join(" ")
}

impl Scripts {
    pub fn new() -> Result<Self, String> {
        Self::create().map_err(message)
    }

    fn create() -> mlua::Result<Self> {
        let lua = Lua::new_with(
            StdLib::TABLE | StdLib::STRING | StdLib::MATH,
            LuaOptions::default(),
        )?;
        lua.set_memory_limit(MEMORY_LIMIT)?;
        // The base library can still read files and load bytecode.
        for name in ["dofile", "loadfile", "load", "require", "collectgarbage"] {
            lua.globals().set(name, mlua::Nil)?;
        }
        let spent = Rc::new(Cell::new(0));
        let counter = spent.clone();
        lua.set_global_hook(
            HookTriggers::new().every_nth_instruction(10_000),
            move |_, _| {
                counter.set(counter.get() + 1);
                if counter.get() > BUDGET {
                    Err(mlua::Error::RuntimeError("script ran too long".to_owned()))
                } else {
                    Ok(VmState::Continue)
                }
            },
        )?;
        let effects: Rc<RefCell<Vec<Effect>>> = Rc::default();
        let sink = effects.clone();
        let log = lua.create_function(move |_, text: String| {
            let mut sink = sink.borrow_mut();
            if sink.len() < 100 {
                sink.push(Effect::Log(text.chars().take(200).collect()));
            }
            Ok(())
        })?;
        lua.globals().set("log", log.clone())?;
        lua.globals().set("print", log)?;
        let sink = effects.clone();
        lua.globals().set(
            "add_score",
            lua.create_function(move |_, points: i64| {
                sink.borrow_mut().push(Effect::AddScore(points));
                Ok(())
            })?,
        )?;
        let sink = effects.clone();
        lua.globals().set(
            "win",
            lua.create_function(move |_, ()| {
                sink.borrow_mut().push(Effect::Win);
                Ok(())
            })?,
        )?;
        Ok(Self {
            lua,
            spent,
            effects,
            environments: Vec::new(),
        })
    }

    /// Loads a script into its own global namespace.
    pub fn compile(&mut self, source: &str, name: &str) -> Result<usize, String> {
        self.spent.set(0);
        let run = || -> mlua::Result<Table> {
            let environment = self.lua.create_table()?;
            let fallback = self.lua.create_table()?;
            fallback.set("__index", self.lua.globals())?;
            environment.set_metatable(Some(fallback))?;
            self.lua
                .load(source)
                .set_name(name)
                .set_mode(mlua::chunk::ChunkMode::Text)
                .set_environment(environment.clone())
                .exec()?;
            Ok(environment)
        };
        let environment = run().map_err(message)?;
        self.environments.push(environment);
        Ok(self.environments.len() - 1)
    }

    /// Runs `function` if the script defines it, updating `transform`.
    /// Returns `false` when the script asked to remove its node.
    pub fn call(
        &mut self,
        script: usize,
        function: &str,
        name: &str,
        transform: &mut Transform,
        dt: f32,
        context: &Context,
    ) -> Result<bool, String> {
        self.spent.set(0);
        let mut run = || -> mlua::Result<bool> {
            let environment = &self.environments[script];
            let Ok(entry) = environment.get::<mlua::Function>(function) else {
                return Ok(true);
            };
            let input = self.lua.create_table()?;
            for (key, held) in context.input.iter() {
                input.set(key, held)?;
            }
            environment.set("input", input)?;
            let game = self.lua.create_table()?;
            game.set("time", context.time)?;
            game.set("score", context.score)?;
            environment.set("game", game)?;
            let positions: Vec<(String, [f32; 3])> = context
                .positions
                .iter()
                .map(|(n, p)| (n.clone(), p.to_array()))
                .collect();
            environment.set(
                "find",
                self.lua.create_function(move |lua, wanted: String| {
                    let Some((_, [x, y, z])) = positions.iter().find(|(n, _)| *n == wanted) else {
                        return Ok(None);
                    };
                    let found = lua.create_table()?;
                    found.set("x", *x)?;
                    found.set("y", *y)?;
                    found.set("z", *z)?;
                    Ok(Some(found))
                })?,
            )?;

            let this = self.lua.create_table()?;
            this.set("name", name)?;
            this.set("t", context.time)?;
            let fields = [
                ("x", transform.position.x),
                ("y", transform.position.y),
                ("z", transform.position.z),
                ("rx", transform.rotation.x),
                ("ry", transform.rotation.y),
                ("rz", transform.rotation.z),
                ("sx", transform.scale.x),
                ("sy", transform.scale.y),
                ("sz", transform.scale.z),
            ];
            for (key, value) in fields {
                this.set(key, value)?;
            }
            entry.call::<()>((this.clone(), dt))?;
            let read = |key: &str| -> mlua::Result<f32> {
                let value: f32 = this.get(key)?;
                if value.is_finite() {
                    Ok(value)
                } else {
                    Err(mlua::Error::RuntimeError(format!("{key} is not finite")))
                }
            };
            transform.position = Vec3::new(read("x")?, read("y")?, read("z")?);
            transform.rotation = Vec3::new(read("rx")?, read("ry")?, read("rz")?);
            transform.scale = Vec3::new(read("sx")?, read("sy")?, read("sz")?);
            Ok(!this.get::<Option<bool>>("destroy")?.unwrap_or(false))
        };
        run().map_err(message)
    }

    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects.borrow_mut())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(source: &str) -> Result<(Transform, Vec<Effect>), String> {
        let mut scripts = Scripts::new()?;
        let id = scripts.compile(source, "test")?;
        let mut transform = Transform::default();
        let positions = [("target".to_owned(), Vec3::new(1.0, 2.0, 3.0))];
        let context = Context {
            input: &Input::default(),
            time: 2.0,
            score: 0,
            positions: &positions,
        };
        scripts.call(id, "update", "node", &mut transform, 0.5, &context)?;
        Ok((transform, scripts.take_effects()))
    }

    #[test]
    fn scripts_move_their_node_and_report() {
        let (t, effects) = run("function update(self, dt)
              self.x = find('target').x + dt
              self.ry = game.time * 10
              add_score(5) log('hi')
            end")
        .unwrap();
        assert_eq!(t.position.x, 1.5);
        assert_eq!(t.rotation.y, 20.0);
        assert_eq!(effects, [Effect::AddScore(5), Effect::Log("hi".into())]);
    }

    #[test]
    fn dangerous_or_runaway_scripts_are_contained() {
        for source in [
            "function update() while true do end end",
            "function update() local t = {} while true do t[#t+1] = string.rep('x', 1000000) end end",
            "function update() io.open('x') end",
            "function update() os.execute('x') end",
            "function update() dofile('x') end",
            "function update() load('return 1')() end",
            "function update(self) self.x = 0/0 end",
        ] {
            assert!(run(source).is_err(), "{source}");
        }
        assert!(run("syntax error here").is_err());
    }
}
