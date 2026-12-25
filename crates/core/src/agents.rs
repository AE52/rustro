//! The programs Rustro can start, and what their terminal titles say about them.

use crate::proto::Status;

pub struct Agent {
    pub name: &'static str,
    pub program: &'static str,
    /// What comes before the first message on the command line; None: the program takes none.
    pub prompt: Option<&'static [&'static str]>,
}

pub const SHELL: &str = "shell";

pub const AGENTS: &[Agent] = &[
    Agent { name: "claude", program: "claude", prompt: Some(&["--"]) },
    Agent { name: "codex", program: "codex", prompt: Some(&["--"]) },
    Agent { name: "gemini", program: "gemini", prompt: Some(&["-i"]) },
    Agent { name: "opencode", program: "opencode", prompt: Some(&["--prompt"]) },
    Agent { name: "aider", program: "aider", prompt: None },
];

/// The program and its arguments. None: no such agent, or it takes no first message.
pub fn command(name: &str, prompt: Option<&str>) -> Option<Vec<String>> {
    let agent = AGENTS.iter().find(|a| a.name == name)?;
    let mut argv = vec![agent.program.to_owned()];
    if let Some(text) = prompt.filter(|p| !p.is_empty()) {
        argv.extend(agent.prompt?.iter().map(|a| a.to_string()));
        argv.push(text.to_owned());
    }
    Some(argv)
}

/// Agents show in the title what they do: a turning sign while they work, a fixed one when they are done.
/// None: the title says nothing about it.
pub fn status_of_title(title: &str) -> Option<Status> {
    let first = title.trim_start().chars().next()?;
    Some(match first {
        '\u{2800}'..='\u{28ff}' | '✦' | '⏲' => Status::Working,
        '✋' => Status::Waiting,
        '✳' | '◇' => Status::Idle,
        _ => {
            let lower = title.to_lowercase();
            if ["action required", "waiting for", "permission"].iter().any(|w| lower.contains(w)) {
                Status::Waiting
            } else {
                return None;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_tell_the_status() {
        assert_eq!(status_of_title("⠂ Fix the parser"), Some(Status::Working));
        assert_eq!(status_of_title("✳ Fix the parser"), Some(Status::Idle));
        assert_eq!(status_of_title("✋ gemini"), Some(Status::Waiting));
        assert_eq!(status_of_title("codex: Action Required"), Some(Status::Waiting));
        assert_eq!(status_of_title("~/src"), None);
        assert_eq!(status_of_title(""), None);
    }

    #[test]
    fn a_message_is_one_argument_and_never_an_option() {
        assert_eq!(command("claude", Some("--help; rm x")).unwrap(), ["claude", "--", "--help; rm x"]);
        assert_eq!(command("claude", None).unwrap(), ["claude"]);
        assert_eq!(command("aider", Some("hi")), None);
        assert_eq!(command("nothing", None), None);
    }
}
