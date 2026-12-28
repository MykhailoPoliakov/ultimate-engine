//! Who may join: the owner key and named members. Kept next to the project,
//! never inside it, so sharing the project does not share the keys.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::protocol::{Role, new_key, verify};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Member {
    pub name: String,
    pub key: String,
    #[serde(default)]
    pub role: Role,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Team {
    /// Signs in anyone with edit rights.
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub members: Vec<Member>,
    /// The next unused block of node ids.
    #[serde(default)]
    pub next_block: u64,
}

impl Team {
    /// `game.ult` keeps its team in `game.ult.team.json`.
    pub fn path(project: &Path) -> PathBuf {
        let mut name = project.file_name().unwrap_or_default().to_os_string();
        name.push(".team.json");
        project.with_file_name(name)
    }

    /// Loads the team of a project, creating an owner key the first time.
    pub fn load(project: &Path) -> Result<Self, String> {
        let path = Self::path(project);
        let mut team: Team = match std::fs::read(&path) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Team::default(),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        if team.key.is_empty() {
            team.key = new_key();
            team.save(project)?;
        }
        Ok(team)
    }

    pub fn save(&self, project: &Path) -> Result<(), String> {
        let path = Self::path(project);
        let text = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        // A unique name, so concurrent writers never collide.
        let temporary = path.with_extension(format!("{}.tmp", &new_key()[..8]));
        std::fs::write(&temporary, text)
            .and_then(|()| std::fs::rename(&temporary, &path))
            .map_err(|e| {
                let _ = std::fs::remove_file(&temporary);
                format!("{}: {e}", path.display())
            })
    }

    /// Adds or renews a member and returns their new key.
    pub fn add(&mut self, name: &str, role: Role) -> String {
        let key = new_key();
        self.remove(name);
        self.members.push(Member {
            name: name.to_owned(),
            key: key.clone(),
            role,
        });
        key
    }

    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.members.len();
        self.members.retain(|m| m.name != name);
        self.members.len() != before
    }

    /// The role granted by a sign in proof. A member's key only works with
    /// their own name; the owner key works with any name.
    pub fn authenticate(&self, name: &str, nonce: &str, proof: &str) -> Option<Role> {
        if let Some(member) = self.members.iter().find(|m| m.name == name)
            && verify(&member.key, nonce, proof)
        {
            return Some(member.role);
        }
        verify(&self.key, nonce, proof).then_some(Role::Edit)
    }
}
