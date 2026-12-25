//! Natural language requests answered by any chat model. The model replies
//! with engine script; queries are fed back so it can look before it builds,
//! and errors are returned so it can repair them.

use ultimate_engine_script::{Session, help, tokens};

/// How many times the model may answer one request.
const MAX_ROUNDS: u32 = 5;
/// Longer scenes are summarised instead of listed.
const LISTING_LIMIT: usize = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub role: Role,
    pub text: String,
}

/// A source of chat completions. Implementations decide where the model runs.
pub trait Provider: Send + Sync {
    fn complete(&self, system: &str, messages: &[Message]) -> Result<String, String>;

    fn name(&self) -> String;
}

/// The language reference and generator list, small enough to send each time.
pub fn system_prompt(session: &Session) -> String {
    let generators: Vec<String> = session
        .generators()
        .into_iter()
        .map(|(name, params)| {
            let params: String = params.iter().map(|(k, v)| format!(" {k}={v}")).collect();
            format!("{name}{params}")
        })
        .collect();
    let topics = ["shapes", "edit", "materials", "game", "anim", "lang"]
        .map(|topic| help(Some(topic)))
        .join("\n");
    format!(
        "You build 3D scenes and games in Ultimate Engine. Answer with engine script in one \
         ``` block and at most one sentence outside it. Prefer generators, loops and def. \
         To inspect first, send only queries (ls, info name, summary, collisions) and you will \
         get the answers back.\n{}\n{topics}\nGenerators: {}",
        help(None),
        generators.join("; ")
    )
}

/// What the model needs to know about the current scene.
pub fn context(session: &mut Session) -> String {
    let query = if session.current_scene().len() <= LISTING_LIMIT {
        "ls"
    } else {
        "summary"
    };
    session.run(query).map(|r| r.text()).unwrap_or_default()
}

/// The code of the first fenced block, or the whole reply if there is none.
pub fn extract_script(reply: &str) -> Option<&str> {
    let Some(start) = reply.find("```") else {
        let text = reply.trim();
        return (!text.is_empty()).then_some(text);
    };
    let body = &reply[start + 3..];
    // Skip a language tag on the opening line.
    let body = body.split_once('\n').map_or("", |(_, rest)| rest);
    let body = body.split_once("```").map_or(body, |(code, _)| code);
    let body = body.trim();
    (!body.is_empty()).then_some(body)
}

/// What to do after a reply.
#[derive(Debug, PartialEq)]
pub enum Step {
    /// Send the conversation to the model again.
    Continue,
    /// The scene was changed; the text says how.
    Done(String),
    Failed(String),
}

/// One request and the exchange needed to satisfy it. Network calls are left
/// to the caller, so user interfaces can make them off the main thread.
pub struct Conversation {
    pub system: String,
    pub messages: Vec<Message>,
    rounds: u32,
}

impl Conversation {
    pub fn new(session: &mut Session, request: &str) -> Self {
        let system = system_prompt(session);
        let scene = context(session);
        Self {
            system,
            messages: vec![Message {
                role: Role::User,
                text: format!("Scene:\n{scene}\n\nRequest: {request}"),
            }],
            rounds: 0,
        }
    }

    /// Approximate tokens sent and received so far.
    pub fn token_estimate(&self) -> usize {
        tokens(self.system.len()) * self.rounds.max(1) as usize
            + self
                .messages
                .iter()
                .map(|m| tokens(m.text.len()))
                .sum::<usize>()
    }

    /// Applies a model reply to the session.
    pub fn handle(&mut self, session: &mut Session, reply: &str) -> Step {
        self.rounds += 1;
        self.messages.push(Message {
            role: Role::Assistant,
            text: reply.to_owned(),
        });
        let Some(script) = extract_script(reply) else {
            return Step::Failed("the model sent an empty reply".into());
        };
        let changes = session.history.changes();
        let follow_up = match session.run(script) {
            Ok(report) if session.history.changes() != changes => {
                return Step::Done(report.text());
            }
            Ok(report) => format!("Results:\n{}\nContinue with the request.", report.text()),
            Err(error) => format!("Error: {error}\nNothing changed. Send the corrected script."),
        };
        if self.rounds >= MAX_ROUNDS {
            return Step::Failed(format!("gave up after {MAX_ROUNDS} replies: {follow_up}"));
        }
        self.messages.push(Message {
            role: Role::User,
            text: follow_up,
        });
        Step::Continue
    }
}

/// Carries out a request, blocking until the model is done.
pub fn ask(
    provider: &dyn Provider,
    session: &mut Session,
    request: &str,
) -> Result<String, String> {
    let mut conversation = Conversation::new(session, request);
    loop {
        let reply = provider.complete(&conversation.system, &conversation.messages)?;
        match conversation.handle(session, &reply) {
            Step::Continue => {}
            Step::Done(report) => {
                return Ok(format!(
                    "{report}\n(~{} tokens with {})",
                    conversation.token_estimate(),
                    provider.name()
                ));
            }
            Step::Failed(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use ultimate_engine_core::World;

    struct Scripted(Mutex<Vec<&'static str>>);

    impl Provider for Scripted {
        fn complete(&self, system: &str, messages: &[Message]) -> Result<String, String> {
            assert!(system.contains("Generators:") && system.contains("table w="));
            assert_eq!(messages.last().map(|m| m.role), Some(Role::User));
            Ok(self.0.lock().unwrap().remove(0).to_owned())
        }

        fn name(&self) -> String {
            "scripted".into()
        }
    }

    #[test]
    fn queries_and_mistakes_are_fed_back_until_the_scene_changes() {
        let mut session = Session::new(World::new("t"));
        let provider = Scripted(Mutex::new(vec![
            "Let me look.\n```\nsummary\n```",
            "```ues\nbx a\n```",
            "Done:\n```\nbox a\n```",
        ]));
        let out = ask(&provider, &mut session, "add a box").unwrap();
        assert!(out.starts_with("ok +1 nodes: a"), "{out}");
        assert_eq!(session.current_scene().len(), 1);

        let mut conversation = Conversation::new(&mut session, "again");
        for _ in 1..MAX_ROUNDS {
            assert_eq!(
                conversation.handle(&mut session, "nonsense"),
                Step::Continue
            );
        }
        assert!(matches!(
            conversation.handle(&mut session, "nonsense"),
            Step::Failed(_)
        ));
    }

    #[test]
    fn scripts_are_found_inside_replies() {
        assert_eq!(extract_script("a\n```text\nbox\n```\nb"), Some("box"));
        assert_eq!(extract_script("  box a "), Some("box a"));
        assert_eq!(extract_script("```\n```"), None);
    }
}
