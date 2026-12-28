//! Bash-tool agent loop — mirrors `packages/ai/examples/tools/bash-agent.ts`.

// #region hero
use std::process::Command;

use opencode_ai::providers::anthropic::Anthropic;
use opencode_ai::{AiError, Client, Result, TextRequest, Tool, ToolFailure};
use schemars::JsonSchema;
use serde::Deserialize;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BashInput {
    command: String,
}
// #endregion

use std::fs;
use std::path::Path;

use opencode_ai::Model;

const FIXTURE_FILES: &[&str] = &[
    "index.ts",
    "agent.ts",
    "tools.ts",
    "stream.ts",
    "loop.ts",
    "message.ts",
    "model.ts",
    "provider.ts",
    "error.ts",
    "media.ts",
    "cache.ts",
    "config.ts",
];

fn normalize_output(raw: &str, cwd: &Path) -> String {
    let real = fs::canonicalize(cwd)
        .unwrap_or_else(|_| cwd.to_path_buf())
        .to_string_lossy()
        .into_owned();
    let cwd_str = cwd.to_string_lossy();
    let replaced = raw
        .replace(&real, "/workspace")
        .replace(cwd_str.as_ref(), "/workspace");
    let lines: Vec<String> = replaced
        .trim()
        .lines()
        .map(str::trim)
        .filter(|line| {
            !line
                .strip_prefix("total ")
                .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
        })
        .map(|line| {
            let parts: Vec<&str> = line.split_whitespace().collect();
            let is_ls_long = parts.len() >= 9
                && parts[0].len() >= 10
                && matches!(
                    parts[0].as_bytes()[0],
                    b'-' | b'd' | b'l' | b'c' | b'b' | b'p' | b's'
                )
                && parts[1].bytes().all(|b| b.is_ascii_digit());
            if is_ls_long {
                parts[8..].join(" ")
            } else {
                line.to_owned()
            }
        })
        .collect();
    let (mut files, mut head): (Vec<String>, Vec<String>) =
        lines.into_iter().partition(|line| line.starts_with("./"));
    files.sort_unstable();
    head.extend(files);
    head.join("\n")
}

fn run_in_fixture(command: &str, cwd: &Path) -> std::result::Result<String, ToolFailure> {
    const ALLOWED: &[&str] = &[
        "find", "ls", "wc", "echo", "pwd", "grep", "sort", "head", "tail", "true",
    ];
    let checked = command.replace("2>/dev/null", "");
    const FORBIDDEN_FLAGS: &[&str] = &[
        "-exec", "-execdir", "-ok", "-okdir", "-delete", "-fprint", "-fprint0", "-fprintf", "-fls",
    ];
    if checked.contains("..") || checked.chars().any(|c| matches!(c, '>' | '<' | '`' | '$')) {
        return Err(ToolFailure::from(format!(
            "Refused unsafe fixture command: {command}"
        )));
    }
    for segment in checked.split(['|', ';', '&', '\n']) {
        let words: Vec<String> = segment
            .split_whitespace()
            .map(|tok| tok.replace(['\'', '"', '\\'], ""))
            .filter(|tok| !tok.is_empty())
            .collect();
        let Some(bin) = words.first().map(String::as_str) else {
            continue;
        };
        if !ALLOWED.contains(&bin) {
            return Err(ToolFailure::from(format!(
                "Refused command binary {bin:?}: {command}"
            )));
        }
        if words.iter().any(|w| {
            FORBIDDEN_FLAGS.contains(&w.as_str())
                || w.starts_with('/')
                || w.starts_with('~')
                || (bin == "sort" && (w.starts_with("-o") || w.starts_with("--output")))
        }) {
            return Err(ToolFailure::from(format!(
                "Refused unsafe fixture command: {command}"
            )));
        }
    }
    let output = Command::new("sh")
        .args(["-c", command])
        .current_dir(cwd)
        .output()
        .map_err(|err| ToolFailure::from(err.to_string()))?;
    Ok(normalize_output(
        &String::from_utf8_lossy(&output.stdout),
        cwd,
    ))
}

pub async fn run(client: &Client, model: Model) -> Result<String> {
    let dir = std::env::temp_dir().join(format!(
        "opencode-ai-bash-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    let src_dir = dir.join("src");
    fs::create_dir_all(&src_dir).map_err(|err| AiError::invalid_request(err.to_string()))?;
    fs::write(dir.join("package.json"), "{\"name\":\"demo\"}\n")
        .map_err(|err| AiError::invalid_request(err.to_string()))?;
    for name in FIXTURE_FILES {
        fs::write(src_dir.join(name), "")
            .map_err(|err| AiError::invalid_request(err.to_string()))?;
    }

    let fixture = dir.clone();
    // #region bash-agent
    let bash =
        Tool::typed::<BashInput>("bash", "Run a shell command").execute(move |input, _ctx| {
            let cwd = fixture.clone();
            async move { run_in_fixture(&input.command, &cwd) }
        });

    let result = client
        .agent_loop(
            TextRequest::prompt(model, "How many TypeScript files are in this repo?").tools([bash]),
        )
        .collect()
        .await;
    // #endregion
    let _ = fs::remove_dir_all(&dir);
    Ok(result?.message.text())
}

#[expect(dead_code)]
async fn hero_example() -> Result<String> {
    // #region hero
    let client = Client::default_http();
    let bash =
        Tool::typed::<BashInput>("bash", "Run a shell command").execute(|input, _ctx| async move {
            let out = Command::new("sh")
                .args(["-c", &input.command])
                .output()
                .map_err(|e| ToolFailure::from(e.to_string()))?;
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        });

    let result = client
        .agent_loop(
            TextRequest::prompt(
                Anthropic::from_env().model("claude-sonnet-5"),
                "How many TypeScript files are in this repo?",
            )
            .tools([bash]),
        )
        .collect()
        .await?;
    // #endregion
    Ok(result.message.text())
}

#[tokio::main]
async fn main() -> Result<()> {
    let model = Anthropic::from_env().model("claude-sonnet-5");
    let answer = run(&Client::default_http(), model).await?;
    println!("{answer}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use opencode_ai::Client;
    use opencode_ai::providers::anthropic::Anthropic;
    use opencode_ai_replay::{CassetteTransport, ReplayOptions};

    use super::run;

    #[tokio::test]
    async fn replays_tools_bash_agent_example() {
        let transport =
            CassetteTransport::load("examples/tools/bash-agent", ReplayOptions::default())
                .expect("cassette loads");
        let client = Client::builder()
            .transport(Arc::new(transport.clone()))
            .build()
            .unwrap();
        let model = Anthropic::from_env()
            .api_key("fixture")
            .model("claude-sonnet-5");

        let answer = run(&client, model).await.unwrap();
        assert!(answer.contains("12"), "got {answer:?}");
        transport.assert_exhausted();
    }
}
