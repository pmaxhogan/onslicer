//! The commands of the page, called by name. Tauri does this by itself for its
//! own windows; the embedded mode (server.rs) has none. Left out are the
//! commands that open a system dialog or start a slicer: the host does those.

use std::time::Instant;

use serde::de::DeserializeOwned;
use serde_json::Value;
use tauri::ipc::{InvokeResponseBody, IpcResponse};
use tauri::{AppHandle, Manager};

use crate::auth;
use crate::checks;
use crate::commands;
use crate::embedded::Embedded;
use crate::server::{Answer, CallError, Passed};
use crate::waf;

struct Args(Value);

impl Args {
    /// By the name the page uses. A missing one is null, as through Tauri.
    fn get<T: DeserializeOwned>(&self, name: &str) -> Result<T, CallError> {
        serde_json::from_value(self.0[name].clone())
            .map_err(|e| CallError::BadCall(format!("bad argument {name}: {e}")))
    }
}

fn done(result: Result<impl IpcResponse, String>) -> Result<Answer, CallError> {
    let body = result
        .and_then(|v| v.body().map_err(|e| e.to_string()))
        .map_err(CallError::Failed)?;
    Ok(match body {
        InvokeResponseBody::Json(text) => Answer::Json(text),
        InvokeResponseBody::Raw(bytes) => Answer::Raw(bytes),
    })
}

pub async fn call(app: &AppHandle, command: &str, args: Value) -> Result<Answer, CallError> {
    let a = Args(args);
    let h = app.clone();
    match command {
        "get_docs" => done(commands::get_docs(h, a.get("refresh")?).await),
        "get_elements" => done(commands::get_elements(h, a.get("doc")?, a.get("refresh")?).await),
        "peek_parts" => done(commands::peek_parts(h, a.get("docId")?, a.get("elementId")?).await),
        "get_parts" => done(
            commands::get_parts(h, a.get("doc")?, a.get("elementId")?, a.get("refresh")?).await,
        ),
        "get_asm_items" => done(
            commands::get_asm_items(h, a.get("doc")?, a.get("elementId")?, a.get("refresh")?).await,
        ),
        "peek_inputs" => done(commands::peek_inputs(h, a.get("doc")?, a.get("el")?).await),
        "get_inputs" => done(commands::get_inputs(h, a.get("doc")?, a.get("el")?).await),
        "encode_configuration" => done(
            commands::encode_configuration(h, a.get("doc")?, a.get("el")?, a.get("picks")?).await,
        ),
        "get_configured_parts" => done(
            commands::get_configured_parts(h, a.get("doc")?, a.get("el")?, a.get("configuration")?)
                .await,
        ),
        "get_thumb" => done(commands::get_thumb(h, a.get("doc")?).await),
        "get_item_thumb" => {
            let (doc, el, part) = (a.get("doc")?, a.get("el")?, a.get("part")?);
            done(commands::get_item_thumb(h, doc, el, part, a.get("mayAsk")?).await)
        }
        "save_export" => done(commands::save_export(h, a.get("target")?).await),

        "list_tracked" => done(commands::list_tracked(h).await),
        "untrack_export" => done(commands::untrack_export(h, a.get("key")?).await),
        "open_exports" => done(commands::open_exports(h).await),
        "get_auto_save" => done(commands::get_auto_save(h)),
        "get_send_pictures" => done(commands::get_send_pictures(h)),
        "set_send_pictures" => done(commands::set_send_pictures(h, a.get("on")?)),
        "set_auto_save" => done(commands::set_auto_save(h, a.get("on")?)),
        "get_call_stats" => done(Ok(commands::get_call_stats(h, app.state()))),
        "set_call_limit" => done(commands::set_call_limit(h, a.get("limit")?)),
        "get_auth_settings" => done(auth::get_auth_settings(h, app.state()).await),
        "save_auth_settings" => {
            done(auth::save_auth_settings(h, app.state(), a.get("input")?).await)
        }
        "get_project_tool" => done(commands::get_project_tool(h).await),
        "send_to_project" => done(
            commands::send_to_project(
                h,
                a.get("doc")?,
                a.get("el")?,
                a.get("configuration")?,
                a.get("picked")?,
                a.get("to")?,
            )
            .await,
        ),
        "list_projects" => done(commands::list_projects(h).await),
        "read_link" => done(commands::read_link(a.get("text")?)),
        "find_doc" => done(commands::find_doc(h, a.get("id")?).await),
        "read_picks" => done(
            commands::read_picks(h, a.get("doc")?, a.get("el")?, a.get("configuration")?).await,
        ),
        "check_projects" => done(commands::check_projects(h).await),
        "look_at_projects" => {
            commands::look_at_projects(app.state());
            done(Ok(()))
        }
        "get_check_status" => done(commands::get_check_status(app.state(), a.get("after")?).await),
        "set_open_project" => done(checks::opened(app, a.get("open")?, false).await),
        "host_open_project" => done(checks::opened(app, a.get("open")?, true).await),
        "update_project" => {
            done(commands::update_project(h, a.get("path")?, a.get("answers")?).await)
        }
        "stage_update" => done(commands::stage_update(h, a.get("path")?).await),
        "finish_staged" => {
            let (taken, refused) = (a.get("taken")?, a.get("refused")?);
            done(commands::finish_staged(h, a.get("path")?, taken, refused).await)
        }
        "reveal_project" => done(commands::reveal_project(h, a.get("path")?).await),
        "get_project_thumb" => done(commands::get_project_thumb(h, a.get("path")?).await),
        "get_kept_mesh" => {
            let (path, link, sig) = (a.get("path")?, a.get("link")?, a.get("sig")?);
            done(commands::get_kept_mesh(h, path, link, sig).await)
        }
        "get_part_mesh" => {
            let (doc, el, part) = (a.get("doc")?, a.get("el")?, a.get("part")?);
            done(commands::get_part_mesh(h, doc, el, a.get("configuration")?, part).await)
        }
        "get_new_mesh" => done(commands::get_new_mesh(h, a.get("path")?, a.get("link")?).await),
        "get_project_settings" => done(commands::get_project_settings(h)),
        "set_project_settings" => done(commands::set_project_settings(h, a.get("settings")?)),
        "cancel_web_check" => {
            app.state::<Embedded>().cancel_web_check();
            done(Ok(()))
        }
        "take_picked" => {
            app.state::<Embedded>().take_picked();
            done(Ok(()))
        }
        "pick_closed" => {
            let failed = a.get("failed")?;
            app.state::<Embedded>().pick_closed(failed, Instant::now());
            done(Ok(()))
        }
        "pick_open" => {
            app.state::<Embedded>().pick_open(Instant::now());
            done(Ok(()))
        }
        // For a host that cannot show the check: a window of our own.
        "web_check_here" => done(web_check_here(app).await),
        _ => Err(CallError::BadCall(format!("unknown command {command}"))),
    }
}

async fn web_check_here(app: &AppHandle) -> Result<(), String> {
    let url = reqwest::Url::parse(crate::onshape::BASE).map_err(|e| e.to_string())?;
    let cookie = waf::solve(app, &url, true, None, true).await?;
    app.state::<Embedded>().web_check_passed(Passed {
        cookie,
        user_agent: None,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    /// Every `invoke("name"` in `text`.
    fn invoked(text: &str) -> BTreeSet<&str> {
        text.split("invoke")
            .skip(1)
            .filter_map(|rest| {
                let start = rest.find("(\"")?;
                let head = &rest[..start];
                let typed = head.is_empty() || (head.starts_with('<') && head.ends_with('>'));
                typed.then(|| rest[start + 2..].split('"').next())?
            })
            .collect()
    }

    #[test]
    fn every_command_of_the_page_is_there() {
        let page = invoked(include_str!("../../src/api.ts"));
        assert!(page.len() > 25, "{page:?}");
        let here = include_str!("bridge.rs");
        let tauri = include_str!("lib.rs");
        // Dialogs and slicer starts, see the top of the file.
        let host_only = [
            "list_slicers",
            "open_project",
            "pick_library",
            "pick_manual_slicer",
            "pick_template",
            "print_export",
            "rescan_slicers",
            "select_slicer",
        ];
        let embedded_only = [
            "cancel_web_check",
            "pick_closed",
            "pick_open",
            "set_open_project",
            "take_picked",
            "web_check_here",
        ];
        for name in page {
            let bridged = here.contains(&format!("\"{name}\" =>"));
            assert_eq!(bridged, !host_only.contains(&name), "{name} in bridge.rs");
            let known = tauri.contains(&format!("::{name},"));
            assert_eq!(known, !embedded_only.contains(&name), "{name} in lib.rs");
        }
    }
}
