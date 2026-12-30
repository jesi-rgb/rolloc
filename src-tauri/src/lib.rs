pub mod decode;
mod decode_cache;
mod demosaic;
mod export;
mod negative;
mod process;
mod raw;
mod thumb;

/// Exits the app and opens it again, so an installed update takes effect.
#[tauri::command]
fn restart_app(app: tauri::AppHandle) {
  app.request_restart();
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
  tauri::Builder::default()
    .plugin(tauri_plugin_opener::init())
    .plugin(tauri_plugin_dialog::init())
    .plugin(tauri_plugin_fs::init())
    .plugin(tauri_plugin_updater::Builder::new().build())
    .invoke_handler(tauri::generate_handler![
      thumb::generate_thumb,
      raw::raw_thumb,
      raw::raw_decode,
      decode::decode_image_rgba,
      decode_cache::decode_cache_probe,
      export::export_jpeg,
      export::export_native,
      export::export_image_native,
      restart_app,
    ])
    .setup(|app| {
      if cfg!(debug_assertions) {
        app.handle().plugin(
          tauri_plugin_log::Builder::default()
            .level(log::LevelFilter::Info)
            .build(),
        )?;
      }
      Ok(())
    })
    .run(tauri::generate_context!())
    .expect("error while running tauri application");
}
