//! The programs Rustro can start, and what their terminal titles say about them.

use std::path::Path;

use serde_json::{Value, json};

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

/// The events of Claude Code that tell what it does.
const CLAUDE_EVENTS: &[&str] =
    &["SessionStart", "UserPromptSubmit", "PreToolUse", "PermissionRequest", "PostToolUse", "PostToolUseFailure", "Stop", "StopFailure", "Interrupt"];

/// Settings for one session of Claude Code: each event starts `hook`, without a shell. They come on top of the user's own
/// settings, whose files stay as they are.
fn claude_settings(hook: &Path) -> String {
    let call = json!([{ "hooks": [{ "type": "command", "command": hook.to_string_lossy(), "args": ["hook"], "timeout": 5 }] }]);
    json!({ "hooks": CLAUDE_EVENTS.iter().map(|e| (e.to_string(), call.clone())).collect::<serde_json::Map<_, _>>() }).to_string()
}

/// What an event says about the session. None: nothing, or it is about a helper that the agent has started.
pub fn status_of_event(event: &Value) -> Option<Status> {
    if event.get("agent_id").is_some_and(|a| !a.is_null()) && event["hook_event_name"] != "PermissionRequest" {
        return None;
    }
    Some(match event["hook_event_name"].as_str()? {
        "PreToolUse" if matches!(event["tool_name"].as_str(), Some("AskUserQuestion" | "ExitPlanMode")) => Status::Waiting,
        "PermissionRequest" => Status::Waiting,
        "UserPromptSubmit" | "PreToolUse" | "PostToolUse" | "PostToolUseFailure" => Status::Working,
        "SessionStart" | "Stop" | "StopFailure" | "Interrupt" => Status::Idle,
        _ => return None,
    })
}

/// The conversation that an event belongs to. None: nothing was said in it yet, so there is nothing to go on with.
pub fn conversation_of_event(event: &Value) -> Option<&str> {
    event["session_id"].as_str().filter(|_| event["hook_event_name"] != "SessionStart")
}

/// A name of a conversation that can stand on a command line without being taken for an option.
pub fn is_conversation(name: &str) -> bool {
    name.len() <= 64 && name.starts_with(|c: char| c.is_ascii_alphanumeric()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// The program and its arguments to go on with a conversation. None: the agent cannot.
pub fn continue_command(name: &str, conversation: &str, hook: Option<&Path>) -> Option<Vec<String>> {
    if name != "claude" || !is_conversation(conversation) {
        return None;
    }
    let mut argv = command(name, None, hook)?;
    argv.extend(["--resume".to_owned(), conversation.to_owned()]);
    Some(argv)
}

/// The program and its arguments. None: no such agent, or it takes no first message. `hook` is the program that agents
/// tell what they do, if they can.
pub fn command(name: &str, prompt: Option<&str>, hook: Option<&Path>) -> Option<Vec<String>> {
    let agent = AGENTS.iter().find(|a| a.name == name)?;
    let mut argv = vec![agent.program.to_owned()];
    if let Some(hook) = hook.filter(|_| name == "claude") {
        argv.extend(["--settings".to_owned(), claude_settings(hook)]);
    }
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
        '\u{2800}'..='\u{28ff}' | '◐'..='◓' | '✦' | '⏲' => Status::Working,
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
        assert_eq!(status_of_title("◑ Fix the parser"), Some(Status::Working));
        assert_eq!(status_of_title("✳ Fix the parser"), Some(Status::Idle));
        assert_eq!(status_of_title("✋ gemini"), Some(Status::Waiting));
        assert_eq!(status_of_title("codex: Action Required"), Some(Status::Waiting));
        assert_eq!(status_of_title("~/src"), None);
        assert_eq!(status_of_title(""), None);
    }

    #[test]
    fn a_message_is_one_argument_and_never_an_option() {
        assert_eq!(command("claude", Some("--help; rm x"), None).unwrap(), ["claude", "--", "--help; rm x"]);
        assert_eq!(command("claude", None, None).unwrap(), ["claude"]);
        assert_eq!(command("aider", Some("hi"), None), None);
        assert_eq!(command("nothing", None, None), None);
    }

    #[test]
    fn claude_is_told_where_to_report() {
        let argv = command("claude", Some("hi"), Some(Path::new("/a b/rustro"))).unwrap();
        assert_eq!((argv[1].as_str(), &argv[3..]), ("--settings", &["--".to_owned(), "hi".to_owned()][..]));
        let settings: Value = serde_json::from_str(&argv[2]).unwrap();
        let hook = &settings["hooks"]["Stop"][0]["hooks"][0];
        assert_eq!((hook["command"].as_str(), hook["args"][0].as_str()), (Some("/a b/rustro"), Some("hook")));
        assert_eq!(command("codex", None, Some(Path::new("/x"))).unwrap(), ["codex"]);
    }

    #[test]
    fn a_conversation_is_gone_on_with() {
        let id = "0f8fad5b-d9cb-469f-a165-70867728950e";
        assert_eq!(continue_command("claude", id, None).unwrap(), ["claude", "--resume", id]);
        for bad in ["", "--help", "-x", "a b", "a;b", "../a"] {
            assert_eq!(continue_command("claude", bad, None), None, "{bad:?}");
        }
        assert_eq!(continue_command("shell", id, None), None);
        assert_eq!(conversation_of_event(&json!({"hook_event_name": "SessionStart", "session_id": id})), None);
        assert_eq!(conversation_of_event(&json!({"hook_event_name": "Stop", "session_id": id})), Some(id));
    }

    #[test]
    fn events_tell_the_status() {
        let status = |event: &str, more: Value| {
            let mut e = more;
            e["hook_event_name"] = event.into();
            status_of_event(&e)
        };
        assert_eq!(status("UserPromptSubmit", json!({})), Some(Status::Working));
        assert_eq!(status("PreToolUse", json!({"tool_name": "Bash"})), Some(Status::Working));
        assert_eq!(status("PreToolUse", json!({"tool_name": "AskUserQuestion"})), Some(Status::Waiting));
        assert_eq!(status("PermissionRequest", json!({"agent_id": "a"})), Some(Status::Waiting));
        assert_eq!(status("PreToolUse", json!({"agent_id": "a", "tool_name": "Bash"})), None);
        assert_eq!(status("Stop", json!({})), Some(Status::Idle));
        assert_eq!(status("Something", json!({})), None);
        assert_eq!(status_of_event(&json!("nonsense")), None);
    }
}
