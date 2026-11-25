//! Settings → MCP servers reach the Cursor SDK beside the injected zeron one.
use std::process::Stdio;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

#[tokio::test]
async fn user_servers_reach_the_sdk_as_plain_maps() {
    let dir = tempfile::tempdir().unwrap();
    let package = dir.path().join("node_modules/@cursor/sdk");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(
        package.join("package.json"),
        r#"{"type":"module","exports":"./index.mjs"}"#,
    )
    .unwrap();
    std::fs::write(
        package.join("index.mjs"),
        include_str!("fixtures/fake-cursor-sdk.mjs"),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("shim.mjs"),
        include_str!("../src/cursor/shim.mjs"),
    )
    .unwrap();

    let mut child = tokio::process::Command::new("node")
        .arg(dir.path().join("shim.mjs"))
        .env("ZERON_CURSOR_STATE_DIR", dir.path().join("state"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
    let frame = serde_json::json!({
        "op": "run",
        "prompt": "normal",
        "cwd": dir.path(),
        "mcp": { "name": "zeron", "command": "zeron", "args": ["mcp"], "env": {} },
        "userMcp": [
            {
                "type": "http",
                "name": "slack-spacexaifte",
                "url": "https://mcp.example/slack",
                "headers": [
                    { "name": "Authorization", "value": "Bearer t" },
                    { "name": "X-Agent-Client", "value": "Zeron abc" },
                ],
            },
            {
                "name": "github",
                "command": "npx",
                "args": ["-y", "server-github"],
                "env": [{ "name": "GITHUB_TOKEN", "value": "ghp" }],
                "cwd": "/repo",
            },
        ],
    });
    stdin
        .write_all(format!("{frame}\n").as_bytes())
        .await
        .unwrap();
    loop {
        let line = tokio::time::timeout(std::time::Duration::from_secs(5), lines.next_line())
            .await
            .expect("bounded frame")
            .unwrap()
            .expect("shim closed early");
        let frame: serde_json::Value = serde_json::from_str(&line).unwrap();
        if frame["status"] == "finished" {
            break;
        }
    }
    drop(stdin);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(4), child.wait()).await;

    let options: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("mcp-options.json")).unwrap())
            .unwrap();
    let servers = &options["mcpServers"];
    assert_eq!(servers["zeron"]["command"], "zeron");
    assert_eq!(
        servers["slack-spacexaifte"],
        serde_json::json!({
            "type": "http",
            "url": "https://mcp.example/slack",
            "headers": { "Authorization": "Bearer t", "X-Agent-Client": "Zeron abc" },
        })
    );
    assert_eq!(
        servers["github"],
        serde_json::json!({
            "type": "stdio",
            "command": "npx",
            "args": ["-y", "server-github"],
            "env": { "GITHUB_TOKEN": "ghp" },
            "cwd": "/repo",
        })
    );
}
