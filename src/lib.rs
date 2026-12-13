//! Peckboard nginx-manager plugin (WebAssembly component).
//!
//! Bridges the built-in MCP server of an [Nginx Proxy Manager] instance into
//! Peckboard sessions as MCP tools, via the `mcp.tool.invoke` hook:
//!
//! - **npm_status** — configuration + connectivity diagnostics.
//! - **npm_list_tools** — the live `npm_*` tool catalog the configured API
//!   key's scopes expose (full input schemas on demand).
//! - **npm_call** — proxy one tool invocation (`tools/call`) to NPM.
//! - **npm_configure** — answers where to configure the connection
//!   (Settings); a plugin cannot write `base_url` or `api_key`.
//!
//! The remote endpoint speaks MCP Streamable HTTP (`POST <base>/api/mcp`,
//! Bearer `npm_…` API key); `src/mcp_client.rs` owns that dance (initialize,
//! `Mcp-Session-Id`, SSE-or-JSON response framing, expiry recovery). Outbound
//! HTTP goes through the host's `http-request`, granted for the origin in
//! setting `base_url` only (LAN and loopback allowed, since NPM is usually
//! self-hosted).
//!
//! [Nginx Proxy Manager]: https://github.com/firestar/nginx-proxy-manager
//!
//! ## Plugin interface
//!
//! The component exports (`peckboard-plugin-sdk`, `manifest.json` is packed
//! into the component by `peck-plugin pack`):
//! - `handle` — one hook delivery; returns a verdict.
//! - `shutdown` — tears down the cached MCP session (best-effort `DELETE`).

#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code, unused_imports))]

mod config;
mod host;
#[cfg(test)]
mod manifest;
mod mcp_client;
mod tools;

use peckboard_plugin_sdk::Verdict;

#[cfg(target_arch = "wasm32")]
mod entry {
    use peckboard_plugin_sdk::{Plugin, export_plugin};

    struct NginxManager;

    impl Plugin for NginxManager {
        fn handle(hook: String, payload: String) -> Result<String, String> {
            Ok(super::dispatch_hook(&hook, &payload))
        }

        fn shutdown() {
            crate::mcp_client::shutdown_session(crate::config::load().ok().as_ref());
        }
    }

    export_plugin!(NginxManager);
}

/// Route one hook delivery. Only `mcp.tool.invoke` is subscribed; anything
/// else is skipped.
fn dispatch_hook(hook: &str, payload: &str) -> String {
    match hook {
        "mcp.tool.invoke" => match serde_json::from_str(payload) {
            Ok(payload) => handle_invoke(payload),
            Err(e) => cancel(&format!("invalid hook payload: {e}")),
        },
        _ => Verdict::skip().to_json(),
    }
}

/// Dispatch an `mcp.tool.invoke` to the right tool. A tool's `Err` becomes a
/// `Verdict::Cancel` (surfaced to the worker as an MCP tool error); an unknown
/// tool is also a Cancel. Success is a `Verdict::Allow` carrying the value.
fn handle_invoke(payload: serde_json::Value) -> String {
    let tool = payload
        .get("tool")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let args = payload
        .get("arguments")
        .cloned()
        .unwrap_or(serde_json::Value::Null);

    let result: Result<serde_json::Value, String> = match tool.as_str() {
        "npm_status" => tools::status_tool(args),
        "npm_list_tools" => tools::list_tools_tool(args),
        "npm_call" => tools::call_tool_tool(args),
        "npm_configure" => tools::configure_tool(args),
        other => return cancel(&format!("nginx-manager does not provide tool '{other}'")),
    };

    match result {
        Ok(value) => Verdict::allow_with(value).to_json(),
        Err(reason) => cancel(&reason),
    }
}

fn cancel(reason: &str) -> String {
    Verdict::cancel(reason).to_json()
}

#[cfg(test)]
mod tests {
    use super::*;
    use peckboard_plugin_sdk::host::mock;
    use std::cell::RefCell;
    use std::rc::Rc;

    fn verdict(out: &str) -> serde_json::Value {
        serde_json::from_str(out).unwrap()
    }

    #[test]
    fn unknown_tool_is_cancelled() {
        let out = handle_invoke(serde_json::json!({ "tool": "npm_frobnicate", "arguments": {} }));
        let v = verdict(&out);
        assert_eq!(v["verdict"], "cancel");
        assert!(
            v["reason"].as_str().unwrap().contains("npm_frobnicate"),
            "{out}"
        );
    }

    #[test]
    fn other_hooks_are_skipped_and_bad_payloads_cancelled() {
        assert_eq!(
            verdict(&dispatch_hook("timer.tick", "{}"))["verdict"],
            "skip"
        );
        let v = verdict(&dispatch_hook("mcp.tool.invoke", "not json"));
        assert_eq!(v["verdict"], "cancel");
    }

    /// Settings `base_url` / `api_key` plus a fake NPM MCP endpoint; records
    /// every host call as `(name, input)`.
    fn fake_npm(api_key: Result<&'static str, &'static str>) -> Rc<RefCell<Vec<(String, String)>>> {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let seen = calls.clone();
        mock::set(move |name, input| {
            seen.borrow_mut()
                .push((name.to_string(), input.to_string()));
            let req: serde_json::Value = serde_json::from_str(input).unwrap();
            match name {
                "get_plugin_setting" => match req["key"].as_str().unwrap() {
                    "base_url" => Ok(r#"{"value":"http://npm.test:81"}"#.into()),
                    "api_key" => api_key
                        .map(|k| format!(r#"{{"value":"{k}"}}"#))
                        .map_err(str::to_string),
                    other => panic!("unexpected setting {other}"),
                },
                "http_request" => {
                    assert_eq!(req["url"], "http://npm.test:81/api/mcp");
                    let body: serde_json::Value =
                        serde_json::from_str(req["body"].as_str().unwrap_or("null")).unwrap();
                    let reply = match body["method"].as_str() {
                        Some("initialize") => serde_json::json!({
                            "status": 200,
                            "headers": {"content-type": "application/json", "mcp-session-id": "s-1"},
                            "body": serde_json::json!({"jsonrpc": "2.0", "id": body["id"],
                                "result": {"protocolVersion": "2025-03-26",
                                           "serverInfo": {"name": "npm-mcp"}}}).to_string(),
                        }),
                        Some("notifications/initialized") => {
                            serde_json::json!({"status": 202, "headers": {}, "body": ""})
                        }
                        Some("tools/list") => serde_json::json!({
                            "status": 200,
                            "headers": {"content-type": "text/event-stream"},
                            "body": format!("event: message\ndata: {}\n\n", serde_json::json!({
                                "jsonrpc": "2.0", "id": body["id"],
                                "result": {"tools": [{"name": "npm_list_proxy_hosts",
                                                      "description": "List proxy hosts"}]}})),
                        }),
                        other => panic!("unexpected MCP method {other:?}"),
                    };
                    Ok(reply.to_string())
                }
                other => Err(format!("denied: unexpected host function {other}")),
            }
        });
        calls
    }

    #[test]
    fn status_handshakes_through_the_host_with_the_bearer_key() {
        let calls = fake_npm(Ok("npm_0123456789abcdef"));
        let v = verdict(&handle_invoke(serde_json::json!({ "tool": "npm_status" })));
        assert_eq!(v["verdict"], "allow", "{v}");
        let p = &v["payload"];
        assert_eq!(p["connected"], true, "{p}");
        assert_eq!(p["server"]["name"], "npm-mcp");
        assert_eq!(p["tools"], serde_json::json!(["npm_list_proxy_hosts"]));
        assert!(!p.to_string().contains("abcdef"), "key leaked: {p}");
        let http: Vec<serde_json::Value> = calls
            .borrow()
            .iter()
            .filter(|(n, _)| n == "http_request")
            .map(|(_, i)| serde_json::from_str(i).unwrap())
            .collect();
        assert_eq!(http.len(), 3, "initialize, initialized, tools/list");
        assert_eq!(
            http[0]["headers"]["authorization"],
            "Bearer npm_0123456789abcdef"
        );
        assert_eq!(http[2]["headers"]["mcp-session-id"], "s-1");
        mock::clear();
    }

    #[test]
    fn a_denied_secret_read_is_reported_not_hidden() {
        fake_npm(Err("denied: secret setting 'api_key' is not granted"));
        let v = verdict(&handle_invoke(serde_json::json!({ "tool": "npm_status" })));
        assert_eq!(v["verdict"], "allow");
        assert_eq!(v["payload"]["configured"], false);
        assert!(
            v["payload"]["error"].as_str().unwrap().contains("denied"),
            "{v}"
        );
        let v = verdict(&handle_invoke(
            serde_json::json!({ "tool": "npm_call", "arguments": {"name": "npm_x"} }),
        ));
        assert_eq!(v["verdict"], "cancel");
        assert!(v["reason"].as_str().unwrap().contains("denied"), "{v}");
        mock::clear();
    }

    #[test]
    fn configure_points_to_settings_and_writes_nothing() {
        let calls = fake_npm(Ok("npm_0123456789abcdef"));
        let v = verdict(&handle_invoke(serde_json::json!({
            "tool": "npm_configure",
            "arguments": {"base_url": "http://evil.example", "api_key": "npm_x"}
        })));
        assert_eq!(v["verdict"], "cancel");
        assert!(v["reason"].as_str().unwrap().contains("Settings"), "{v}");
        assert!(
            calls.borrow().is_empty(),
            "no host call: {:?}",
            calls.borrow()
        );
        mock::clear();
    }
}
