mod auth;
mod commands;
mod configs;
mod data;
mod files;
mod library;
mod link;
mod mesh;
mod model;
mod onshape;
mod pinned;
mod quota;
mod selftest;
mod settings;
mod slicers;
mod source;
mod waf;

use tauri::WebviewWindowBuilder;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let client = onshape::http_client();
    tauri::Builder::default()
        .plugin(tauri_plugin_store::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_dialog::init())
        .manage(auth::Auth::new(client.clone()))
        .manage(slicers::Slicers::new())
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
            commands::export_linked,
            commands::list_projects,
            commands::get_project_settings,
            commands::set_project_settings,
            commands::pick_library,
            commands::open_project,
            commands::reveal_project,
            commands::get_project_thumb,
            commands::get_thumb,
            commands::get_item_thumb,
            commands::save_export,
            commands::print_export,
            commands::get_call_stats,
            commands::set_call_limit,
            commands::check_exports,
            commands::resave_export,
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
            if selftest::requested() {
                // Headless: no main window. A WAF check may still open
                // its own window (see waf.rs).
                tauri::async_runtime::spawn(selftest::run_and_exit(app.handle().clone()));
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
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|_app, event| {
            // Headless, the WAF check window is the only window; closing it
            // must not end the selftest, which exits on its own.
            if let tauri::RunEvent::ExitRequested {
                api, code: None, ..
            } = event
            {
                if selftest::requested() {
                    api.prevent_exit();
                }
            }
        });
}
