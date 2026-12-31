#![deny(clippy::print_stderr)]

#[macro_use]
mod plain_log;

mod auth;
mod bridge;
#[cfg(test)]
mod captures;
mod checks;
mod commands;
mod configs;
mod data;
mod embedded;
mod files;
mod library;
mod link;
mod mesh;
mod model;
mod names;
mod onshape;
mod pictures;
mod pinned;
mod project;
mod quota;
mod receiver;
mod selftest;
mod server;
mod settings;
mod slicers;
mod source;
mod tool;
mod updates;
mod waf;

use embedded::{Start, USAGE};
#[cfg(target_os = "macos")]
use tauri::ActivationPolicy;
use tauri::WebviewWindowBuilder;

/// Whether macOS shows an icon in the Dock, and whether the program takes the focus from the
/// one in front when it starts.
#[cfg(target_os = "macos")]
fn at_start(is_engine: bool) -> (ActivationPolicy, bool) {
    if is_engine {
        // Still able to show a window (waf.rs).
        (ActivationPolicy::Accessory, false)
    } else {
        (ActivationPolicy::Regular, true)
    }
}

/// The token comes first, before anything that takes time. None: a window.
fn embedded_mode() -> Result<Option<embedded::Embedded>, String> {
    let options = match embedded::start_as(std::env::args()) {
        Ok(Start::Serve(options)) => options,
        Ok(Start::Window) => return Ok(None),
        Ok(Start::Print(text)) => {
            println!("{text}");
            std::process::exit(0);
        }
        // Started without arguments, see CLAUDE.md.
        Err(_) if selftest::requested() => return Ok(None),
        Err(e) => return Err(format!("{e}\n{USAGE}")),
    };
    if let Some(dir) = &options.data_dir {
        auth::separate_secrets(dir);
    }
    let token = embedded::read_token(std::io::stdin().lock())?;
    Ok(Some(embedded::Embedded::new(options, token)))
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    plain_log::mask_panics();
    let embedded = match embedded_mode() {
        Ok(embedded) => embedded,
        Err(e) => {
            say!("onslicer: {e}");
            std::process::exit(2);
        }
    };
    let client = onshape::http_client();
    #[cfg(target_os = "macos")]
    let (policy, takes_focus) = at_start(embedded.is_some());
    let mut builder = tauri::Builder::default();
    #[cfg(target_os = "macos")]
    {
        builder = builder.activate_ignoring_other_apps(takes_focus);
    }
    if let Some(state) = embedded {
        builder = builder.manage(state);
    }
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut app = builder
        .plugin(tauri_plugin_store::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_dialog::init())
        .manage(auth::Auth::new(client.clone()))
        .manage(slicers::Slicers::new())
        .manage(checks::Checks::new())
        .manage(onshape::Onshape::new(client))
        .invoke_handler(tauri::generate_handler![
            commands::get_docs,
            commands::get_elements,
            commands::peek_parts,
            commands::get_parts,
            commands::get_asm_items,
            commands::peek_inputs,
            commands::get_inputs,
            commands::encode_configuration,
            commands::get_configured_parts,
            commands::send_to_project,
            commands::get_project_tool,
            commands::pick_template,
            commands::list_projects,
            commands::read_link,
            commands::find_doc,
            commands::read_picks,
            commands::check_projects,
            commands::look_at_projects,
            commands::get_check_status,
            commands::update_project,
            commands::stage_update,
            commands::finish_staged,
            commands::get_project_settings,
            commands::set_project_settings,
            commands::pick_library,
            commands::open_project,
            commands::reveal_project,
            commands::get_project_thumb,
            commands::get_kept_mesh,
            commands::get_new_mesh,
            commands::get_part_mesh,
            commands::get_send_pictures,
            commands::set_send_pictures,
            commands::get_thumb,
            commands::get_item_thumb,
            commands::save_export,
            commands::print_export,
            commands::get_call_stats,
            commands::set_call_limit,
            commands::list_tracked,
            commands::untrack_export,
            commands::open_exports,
            commands::get_auto_save,
            commands::set_auto_save,
            auth::get_auth_settings,
            auth::save_auth_settings,
            slicers::list_slicers,
            slicers::rescan_slicers,
            slicers::pick_manual_slicer,
            slicers::select_slicer,
        ])
        .setup(|app| {
            // Settings, document names and models are nobody else's business.
            let private = data::app_data_dir(app.handle())
                .and_then(|dir| files::private_dir(&dir).map_err(|e| e.to_string()));
            if let Err(e) = private {
                say!("cannot protect the app data folder: {e}");
            }
            if selftest::requested() {
                // Headless: no main window. A WAF check may still open
                // its own window (see waf.rs).
                tauri::async_runtime::spawn(selftest::run_and_exit(app.handle().clone()));
            } else if embedded::active(app.handle()) {
                embedded::start(app.handle())?;
            } else {
                // The window is declared in tauri.conf.json with create=false
                // so that the selftest can skip it.
                let config = app
                    .config()
                    .app
                    .windows
                    .first()
                    .ok_or("no window in tauri.conf.json")?
                    .clone();
                WebviewWindowBuilder::from_config(app.handle(), &config)?.build()?;
            }
            if !selftest::requested() {
                tauri::async_runtime::spawn(checks::run(app.handle().clone()));
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application");
    // Not in `setup`: that runs when the icon is there already.
    #[cfg(target_os = "macos")]
    app.set_activation_policy(policy);
    app.run(|app, event| {
        // Headless, the WAF check window is the only window; closing it
        // must not end the process, which exits on its own.
        if let tauri::RunEvent::ExitRequested {
            api, code: None, ..
        } = event
        {
            if selftest::requested() || embedded::active(app) {
                api.prevent_exit();
            }
        }
    });
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::{at_start, ActivationPolicy};

    /// The engine is a part of another program: no icon in the Dock and no keyboard focus,
    /// also not for a moment. The old desktop window is a program like any other.
    #[test]
    fn the_engine_starts_without_an_icon_or_the_focus() {
        assert!(matches!(
            at_start(true),
            (ActivationPolicy::Accessory, false)
        ));
        assert!(matches!(at_start(false), (ActivationPolicy::Regular, true)));
    }

    /// What is set in `setup` comes too late: tao has shown the icon and taken the focus by
    /// then. Only a look at the screen could tell, so this reads the order of the calls.
    #[test]
    fn the_icon_is_decided_before_the_event_loop() {
        let code = include_str!("lib.rs").split("mod tests").next().unwrap();
        let at = |call: &str| {
            assert_eq!(code.matches(call).count(), 1, "{call}");
            code.find(call).unwrap()
        };
        assert!(at(".activate_ignoring_other_apps(") < at(".build(tauri::generate_context!())"));
        assert!(at(".build(tauri::generate_context!())") < at(".set_activation_policy("));
        assert!(at(".set_activation_policy(") < at(".run(|app, event|"));
    }
}
