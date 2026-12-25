//! Questions about the scene. Answers are deliberately terse so an AI can ask
//! for exactly the context it needs.

use std::collections::BTreeMap;

use glam::Vec3;
use ultimate_engine_core::animation;
use ultimate_engine_core::query::{node_bounds, raycast, scene_bounds};
use ultimate_engine_core::{Behavior, Node, NodeId, NodeKind, Ray, World, project};
use ultimate_engine_runtime::{Game, Key, collisions, playtest};

use crate::args::{self, Args};
use crate::exec::Session;
use crate::export::{self, vector};
use crate::syntax::{Scope, number};
use crate::{help, tokens};

const LIST_LIMIT: usize = 200;

fn kind_of<'a>(world: &'a World, node: &Node) -> &'a str {
    match node.kind {
        NodeKind::Empty => "group",
        NodeKind::Light(_) => "light",
        NodeKind::Camera(_) => "camera",
        NodeKind::Mesh { asset } => world.asset(asset).map_or("mesh", |a| a.geometry.kind()),
    }
}

impl Session {
    pub(crate) fn query(
        &mut self,
        verb: &str,
        mut args: Args,
        scope: &mut Scope,
    ) -> Result<String, String> {
        match verb {
            "ls" => {
                args.finish("ls", &[])?;
                let roots = match args.name() {
                    Some(pattern) => self.matching(pattern)?,
                    None => self.current_scene().roots().map(|n| n.id).collect(),
                };
                Ok(self.list(&roots))
            }
            "info" => {
                args.finish("info", &[])?;
                let target = args.name().ok_or("use: info name")?.to_owned();
                let found = self.matching(&target)?;
                let mut out: Vec<String> = found.iter().take(5).map(|&id| self.info(id)).collect();
                if found.len() > 5 {
                    out.push(format!("... {} more", found.len() - 5));
                }
                Ok(out.join("\n"))
            }
            "summary" => Ok(self.summary()),
            "find" => self.find(args, scope),
            "bounds" => {
                args.finish("bounds", &[])?;
                let bounds = match args.name() {
                    Some(target) => {
                        let ids = self.matching(target)?;
                        let scene = self.world.scene(self.scene).ok_or("no scene")?;
                        ids.iter()
                            .fold(ultimate_engine_core::Aabb::EMPTY, |b, &id| {
                                b.union(node_bounds(&self.world, scene, id, &mut self.cache))
                            })
                    }
                    None => {
                        let scene = self.world.scene(self.scene).ok_or("no scene")?;
                        scene_bounds(&self.world, scene, &mut self.cache)
                    }
                };
                Ok(if bounds.is_empty() {
                    "empty".into()
                } else {
                    format!(
                        "min={} max={} size={} center={}",
                        vector(bounds.min),
                        vector(bounds.max),
                        vector(bounds.size()),
                        vector(bounds.center())
                    )
                })
            }
            "collisions" => {
                let tolerance = args.float("tolerance", scope)?.unwrap_or(0.005);
                args.finish("collisions", &["tolerance"])?;
                let only = match args.name() {
                    Some(target) => Some(self.matching(target)?),
                    None => None,
                };
                let scene = self.world.scene(self.scene).ok_or("no scene")?;
                let found = collisions(&self.world, scene, tolerance, &mut self.cache);
                let name = |id: NodeId| scene.get(id).map_or("?", |n| n.name.as_str());
                let lines: Vec<String> = found
                    .iter()
                    .filter(|(a, b, _)| {
                        only.as_ref().is_none_or(|o| o.contains(a) || o.contains(b))
                    })
                    .take(LIST_LIMIT)
                    .map(|&(a, b, depth)| {
                        format!("{} x {} depth={}", name(a), name(b), number(depth))
                    })
                    .collect();
                Ok(if lines.is_empty() {
                    "no collisions".into()
                } else {
                    lines.join("\n")
                })
            }
            "raycast" => {
                let from = args
                    .vec3("from", scope)?
                    .ok_or("raycast from=x,y,z dir=x,y,z")?;
                let direction = args.vec3("dir", scope)?.unwrap_or(Vec3::NEG_Y);
                args.finish("raycast", &["from", "dir"])?;
                let scene = self.world.scene(self.scene).ok_or("no scene")?;
                let hit = raycast(
                    &self.world,
                    scene,
                    Ray::new(from, direction),
                    &mut self.cache,
                );
                Ok(match hit {
                    Some(hit) => format!(
                        "hit {} at {} distance={}",
                        scene.get(hit.node).map_or("?", |n| n.name.as_str()),
                        vector(hit.point),
                        number(hit.distance)
                    ),
                    None => "no hit".into(),
                })
            }
            "mats" => Ok(self
                .world
                .materials()
                .map(export::material_line)
                .collect::<Vec<_>>()
                .join("\n")),
            "scenes" => Ok(self
                .world
                .scenes()
                .map(|s| {
                    let current = if s.id == self.scene { " *" } else { "" };
                    format!("{} ({} nodes){current}", s.name, s.len())
                })
                .collect::<Vec<_>>()
                .join("\n")),
            "defs" => Ok(self
                .generators()
                .into_iter()
                .map(|(name, params)| {
                    let params: String = params.iter().map(|(k, v)| format!(" {k}={v}")).collect();
                    format!("{name}{params}")
                })
                .collect::<Vec<_>>()
                .join("\n")),
            "sources" => Ok(match args.name() {
                Some(path) => self
                    .world
                    .source(path)
                    .ok_or_else(|| format!("no code file {path}"))?
                    .to_owned(),
                None => self
                    .world
                    .sources()
                    .map(|(path, text)| format!("{path} ({} lines)", text.lines().count()))
                    .collect::<Vec<_>>()
                    .join("\n"),
            }),
            "sim" => self.simulate(&args, scope),
            "stats" => self.stats(),
            "export" => {
                args.finish("export", &[])?;
                let only = match args.name() {
                    Some(target) => Some(self.matching(target)?[0]),
                    None => None,
                };
                Ok(export::scene(&self.world, self.current_scene(), only))
            }
            "help" => Ok(help(args.name()).to_owned()),
            other => Err(format!("unknown query {other}")),
        }
    }

    fn matching(&self, pattern: &str) -> Result<Vec<NodeId>, String> {
        let found = self.find_nodes(pattern, None);
        if found.is_empty() {
            return Err(format!("no node '{pattern}'"));
        }
        Ok(found)
    }

    /// `name kind size @position material flags`
    fn line(&mut self, id: NodeId) -> String {
        let scene = self.world.scene(self.scene).expect("current scene");
        let Some(node) = scene.get(id) else {
            return String::new();
        };
        let mut words = vec![node.name.clone(), kind_of(&self.world, node).to_owned()];
        if let Some(asset) = node.asset().and_then(|a| self.world.asset(a)) {
            let size = self.cache.get(asset, 2).bounds().size() * node.transform.scale.abs();
            words.push(format!(
                "{}x{}x{}",
                number(size.x),
                number(size.y),
                number(size.z)
            ));
        }
        words.push(format!("@{}", vector(node.transform.position)));
        if let Some(material) = node.material.and_then(|m| self.world.material(m)) {
            words.push(material.name.clone());
        }
        if !node.tags.is_empty() {
            words.push(format!("#{}", node.tags.join(" #")));
        }
        words.extend(node.behaviors.iter().map(|b| format!("+{}", b.kind())));
        if !node.visible {
            words.push("(hidden)".into());
        }
        words.join(" ")
    }

    fn list(&mut self, roots: &[NodeId]) -> String {
        let mut lines = Vec::new();
        let mut stack: Vec<(NodeId, usize)> = roots.iter().rev().map(|&id| (id, 0)).collect();
        let mut total = 0;
        while let Some((id, depth)) = stack.pop() {
            total += 1;
            if lines.len() < LIST_LIMIT {
                let line = self.line(id);
                lines.push(format!("{}{line}", "  ".repeat(depth)));
            }
            let children: Vec<NodeId> = self.current_scene().children(id).map(|n| n.id).collect();
            stack.extend(children.into_iter().rev().map(|c| (c, depth + 1)));
        }
        if total > lines.len() {
            lines.push(format!(
                "... {} more (narrow with ls name*)",
                total - lines.len()
            ));
        }
        if lines.is_empty() {
            "(empty scene)".into()
        } else {
            lines.join("\n")
        }
    }

    fn info(&mut self, id: NodeId) -> String {
        let header = self.line(id);
        let scene = self.world.scene(self.scene).expect("current scene");
        let Some(node) = scene.get(id) else {
            return header;
        };
        let mut lines = vec![header];
        if let Some(asset) = node.asset().and_then(|a| self.world.asset(a)) {
            let modifiers = export::modifiers(&asset.modifiers);
            lines.push(
                format!("  shape: {} {modifiers}", export::geometry(&asset.geometry))
                    .trim_end()
                    .to_owned(),
            );
            let users = self.world.asset_users(asset.id);
            if users > 1 {
                lines.push(format!("  shared by {users} nodes"));
            }
        }
        if let NodeKind::Light(l) = node.kind {
            lines.push(format!(
                "  power={} range={}",
                number(l.intensity),
                number(l.range)
            ));
        }
        lines.push(format!(
            "  rot={} scale={}",
            vector(node.transform.rotation),
            vector(node.transform.scale)
        ));
        let bounds = node_bounds(&self.world, scene, id, &mut self.cache);
        lines.push(format!(
            "  world: min={} max={}",
            vector(bounds.min),
            vector(bounds.max)
        ));
        if let Some(parent) = node.parent.and_then(|p| scene.get(p)) {
            lines.push(format!("  parent: {}", parent.name));
        }
        let children: Vec<&str> = scene.children(id).map(|n| n.name.as_str()).collect();
        if !children.is_empty() {
            lines.push(format!("  children: {}", children.join(" ")));
        }
        let traits = export::traits(node);
        if !traits.is_empty() {
            lines.push(format!("  {}", traits.join(" ")));
        }
        if let Some(animation) = animation::of(&node.behaviors) {
            let keys = export::key_lines(&node.name, animation);
            lines.extend(keys.iter().map(|line| format!("  {line}")));
        }
        lines.join("\n")
    }

    fn summary(&mut self) -> String {
        let scene = self.world.scene(self.scene).expect("current scene");
        let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
        let mut triangles = 0;
        for node in scene.nodes() {
            *kinds.entry(kind_of(&self.world, node)).or_default() += 1;
            if let Some(asset) = node.asset().and_then(|a| self.world.asset(a)) {
                triangles += self.cache.get(asset, 2).triangle_count();
            }
        }
        let bounds = scene_bounds(&self.world, scene, &mut self.cache);
        let kinds: Vec<String> = kinds.iter().map(|(k, n)| format!("{n} {k}")).collect();
        let tops: Vec<&str> = scene.roots().take(20).map(|n| n.name.as_str()).collect();
        let more = scene.roots().count().saturating_sub(tops.len());
        let mut out = format!(
            "scene {}: {} nodes ({}), {triangles} triangles",
            scene.name,
            scene.len(),
            kinds.join(", ")
        );
        if !bounds.is_empty() {
            out += &format!("\nbounds {} .. {}", vector(bounds.min), vector(bounds.max));
        }
        if !tops.is_empty() {
            out += &format!("\ntop: {}", tops.join(" "));
            if more > 0 {
                out += &format!(" (+{more})");
            }
        }
        let behaviors: Vec<&Behavior> = scene.nodes().flat_map(|n| &n.behaviors).collect();
        if !behaviors.is_empty() {
            let count = |kind: &str| behaviors.iter().filter(|b| b.kind() == kind).count();
            out += &format!(
                "\ngame: {} player, {} collectibles, {} hazards, {} goals",
                count("player"),
                count("collect"),
                count("hazard"),
                count("goal")
            );
        }
        out
    }

    fn find(&mut self, mut args: Args, scope: &mut Scope) -> Result<String, String> {
        let tag = args.take("tag");
        let kind = args.take("kind");
        let near = args.vec3("near", scope)?;
        let radius = args.float("r", scope)?.unwrap_or(2.0);
        args.finish("find", &["tag", "kind", "near", "r"])?;
        let mut ids: Vec<NodeId> = match args.name() {
            Some(pattern) => self.find_nodes(pattern, None),
            None => self.current_scene().nodes().map(|n| n.id).collect(),
        };
        let scene = self.world.scene(self.scene).ok_or("no scene")?;
        ids.retain(|&id| {
            let Some(node) = scene.get(id) else {
                return false;
            };
            tag.as_ref().is_none_or(|t| node.tags.contains(t))
                && kind
                    .as_ref()
                    .is_none_or(|k| kind_of(&self.world, node) == k)
                && near.is_none_or(|p| scene.world_position(id).distance(p) <= radius)
        });
        Ok(if ids.is_empty() {
            "nothing found".into()
        } else {
            let total = ids.len();
            let mut lines: Vec<String> = ids
                .into_iter()
                .take(LIST_LIMIT)
                .map(|id| self.line(id))
                .collect();
            if total > LIST_LIMIT {
                lines.push(format!("... {} more", total - LIST_LIMIT));
            }
            lines.join("\n")
        })
    }

    /// `sim 2 right` or `sim 1:right 0.5:right+jump 2`
    fn simulate(&mut self, args: &Args, scope: &mut Scope) -> Result<String, String> {
        args.finish("sim", &[])?;
        let keys = |text: &str| -> Result<Vec<Key>, String> {
            text.split('+')
                .filter(|k| !k.is_empty())
                .map(|k| {
                    Key::parse(k).ok_or_else(|| {
                        format!("sim: unknown key {k} (left right forward back jump action)")
                    })
                })
                .collect()
        };
        let mut plan = Vec::new();
        let mut words = args.positional.iter().peekable();
        while let Some(word) = words.next() {
            let (seconds, held) = match word.split_once(':') {
                Some((s, k)) => (s, keys(k)?),
                None => {
                    let held = match words.peek() {
                        Some(next) if next.starts_with(|c: char| c.is_alphabetic()) => {
                            keys(words.next().map_or("", String::as_str))?
                        }
                        _ => Vec::new(),
                    };
                    (word.as_str(), held)
                }
            };
            plan.push((held, args::float(seconds, "sim", scope)?));
        }
        if plan.is_empty() {
            plan.push((Vec::new(), 2.0));
        }
        if plan.iter().map(|(_, s)| s).sum::<f32>() > 120.0 {
            return Err("sim is limited to 120 seconds".into());
        }
        let mut game = Game::new(&self.world, self.scene)?;
        playtest(&mut game, &plan);
        let mut lines = vec![game.summary()];
        let events: Vec<_> = game.events().collect();
        let skipped = events.len().saturating_sub(12);
        if skipped > 0 {
            lines.push(format!("... {skipped} earlier events"));
        }
        lines.extend(
            events
                .iter()
                .skip(skipped)
                .map(|e| format!("  {:.1}s {}", e.time, e.text)),
        );
        Ok(lines.join("\n"))
    }

    fn stats(&mut self) -> Result<String, String> {
        let script = export::scene(&self.world, self.current_scene(), None);
        let files = project::files_from_world(&self.world).map_err(|e| e.to_string())?;
        let json: usize = files.values().map(Vec::len).sum();
        let scene = self.current_scene();
        Ok(format!(
            "{} nodes, {} assets, {} materials\nas script ~{} tokens, as project files ~{} tokens",
            scene.len(),
            self.world.assets().count(),
            self.world.materials().count(),
            tokens(script.len()),
            tokens(json),
        ))
    }
}
