pub mod adapter;
pub mod application;
pub mod domain;

use adapter::{
    client::openai::OpenAiClient, config::ClientConfig, frontend::cli::TerminalApprover,
    session_store::jsonl_session_store::JsonlSessionStore,
    tool::{bash_tool::BashTool, file_tool::{EditTool, ReadTool}},
};
use anyhow::{Context, bail};
use application::{
    agent_service::AgentService, model_setting::ModelSetting,
    role::{assistant::Assistant, tool_call_reviewer::ToolCallReviewer},
    session_store::SessionStore,
};
use std::{env, path::{Path, PathBuf}};

const USAGE: &str = "Usage: toy-agent [--workspace PATH | -C PATH] [ui | list | chat <session-id> <message>]\n       toy-agent ui [--workspace PATH | -C PATH]";

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Ui,
    List,
    Chat { id: String, message: String },
}

fn parse_args(args: impl IntoIterator<Item = String>) -> anyhow::Result<(PathBuf, Command)> {
    let mut args = args.into_iter().peekable();
    let mut workspace = None;
    while matches!(args.peek().map(String::as_str), Some("--workspace" | "-C")) {
        let option = args.next().unwrap();
        let path = args.next().filter(|path| !path.is_empty() && !path.starts_with('-'))
            .with_context(|| format!("{option} requires a directory path\n{USAGE}"))?;
        if workspace.replace(PathBuf::from(path)).is_some() {
            bail!("workspace specified more than once\n{USAGE}");
        }
    }
    let command = match args.next().as_deref() {
        None => Command::Ui,
        Some("ui") => {
            if let Some(option) = args.next() {
                if option != "--workspace" && option != "-C" {
                    bail!("unexpected argument: {option}\n{USAGE}");
                }
                let path = args.next().filter(|path| !path.is_empty() && !path.starts_with('-'))
                    .with_context(|| format!("{option} requires a directory path\n{USAGE}"))?;
                if workspace.replace(PathBuf::from(path)).is_some() {
                    bail!("workspace specified more than once\n{USAGE}");
                }
            }
            if let Some(argument) = args.next() {
                bail!("unexpected argument: {argument}\n{USAGE}");
            }
            Command::Ui
        }
        Some("list") => {
            if let Some(argument) = args.next() {
                bail!("unexpected argument: {argument}\n{USAGE}");
            }
            Command::List
        }
        Some("chat") => {
            let id = args.next().filter(|id| !id.is_empty())
                .with_context(|| format!("missing session ID\n{USAGE}"))?;
            let message = args.collect::<Vec<_>>().join(" ");
            if message.is_empty() {
                bail!("missing message\n{USAGE}");
            }
            Command::Chat { id, message }
        }
        Some(command) => bail!("unknown command or option: {command}\n{USAGE}"),
    };
    Ok((workspace.unwrap_or_else(|| PathBuf::from("/tmp")), command))
}

fn canonical_workspace(path: &Path) -> anyhow::Result<PathBuf> {
    let workspace = path.canonicalize()
        .with_context(|| format!("cannot access workspace directory {}", path.display()))?;
    if !workspace.is_dir() {
        bail!("workspace is not a directory: {}", path.display());
    }
    Ok(workspace)
}

fn main() -> anyhow::Result<()> {
    let (workspace, command) = parse_args(env::args().skip(1))?;
    let startup_directory = env::current_dir().context("cannot determine startup directory")?;
    let directory = startup_directory.join(
        env::var_os("TOY_AGENT_SESSIONS").unwrap_or_else(|| ".toy-agent/sessions".into()),
    );
    let workspace = canonical_workspace(&workspace)?;
    // Configuration may contain paths relative to the launch directory.
    let config = match command {
        Command::List => None,
        _ => Some(ClientConfig::load()?),
    };
    env::set_current_dir(&workspace)
        .with_context(|| format!("cannot enter workspace directory {}", workspace.display()))?;
    match command {
        Command::Ui => {
            let config = config.unwrap();
            let has_api_key = !config.api_key.is_empty();
            adapter::frontend::cli::run(create_agent(directory, config, workspace)?, has_api_key)
        }
        Command::List => {
            for id in JsonlSessionStore::new(directory).list()? {
                println!("{id}");
            }
            Ok(())
        }
        Command::Chat { id, message } => {
            let config = config.unwrap();
            if config.api_key.is_empty() || config.model.is_empty() {
                bail!("configure client.api_key and client.model, or set OPENAI_MODEL");
            }
            let mut agent = create_agent(directory, config, workspace)?;
            println!("{}", agent.chat(&id, &message)?);
            Ok(())
        }
    }
}

fn create_agent(directory: PathBuf, config: ClientConfig, workspace: PathBuf) -> anyhow::Result<AgentService> {
    let ClientConfig {
        api_key,
        model: model_id,
        base_url,
    } = config;
    AgentService::new(
        Box::new(OpenAiClient::new(api_key, base_url)),
        Box::new(JsonlSessionStore::new(directory)),
        Box::new(Assistant::new(vec![
            Box::new(BashTool::new(workspace.clone())),
            Box::new(ReadTool::new(workspace.clone())),
            Box::new(EditTool::new(workspace)),
        ])?),
        ToolCallReviewer::new(),
        Box::new(TerminalApprover),
        ModelSetting { model_id },
        10,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> anyhow::Result<(PathBuf, Command)> {
        parse_args(args.iter().map(|arg| (*arg).to_owned()))
    }

    #[test]
    fn parses_workspace_and_existing_commands() {
        assert_eq!(parse(&[]).unwrap(), (PathBuf::from("/tmp"), Command::Ui));
        assert_eq!(parse(&["ui", "--workspace", "/var"]).unwrap(), (PathBuf::from("/var"), Command::Ui));
        assert_eq!(parse(&["-C", "relative", "list"]).unwrap(), (PathBuf::from("relative"), Command::List));
        assert_eq!(parse(&["--workspace", "/var", "chat", "id", "hello", "world"]).unwrap(),
            (PathBuf::from("/var"), Command::Chat { id: "id".into(), message: "hello world".into() }));
    }

    #[test]
    fn argument_errors_include_usage() {
        for args in [&["--workspace"][..], &["ui", "-C"][..], &["chat", "id"][..],
            &["list", "extra"][..], &["--workspace", "/tmp", "ui", "-C", "/var"][..]] {
            let error = parse(args).unwrap_err().to_string();
            assert!(error.contains("Usage:"), "{error}");
        }
    }

    #[test]
    fn validates_workspace_directory() {
        let temp = env::temp_dir();
        assert_eq!(canonical_workspace(&temp).unwrap(), temp.canonicalize().unwrap());
        let missing = temp.join(format!("toy-agent-missing-workspace-{}", std::process::id()));
        assert!(canonical_workspace(&missing).is_err());
        assert!(canonical_workspace(&env::current_exe().unwrap()).is_err());
    }
}
