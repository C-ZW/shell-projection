//! Native pickers behind `choose-key`, `device-pick-files`, `device-pick-folder`,
//! `custom-import` and `custom-export`.
use serde_json::{Value, json};
use shell_projection_service::{Result, Service};
use tauri_plugin_dialog::DialogExt;

pub fn choose_key(app: &tauri::AppHandle, service: &Service) -> Result<Value> {
    Ok(
        match app
            .dialog()
            .file()
            .set_title(service.tr("選擇 SSH 私鑰", "Choose SSH private key"))
            .blocking_pick_file()
        {
            Some(file) => json!(
                file.into_path()
                    .map_err(|e| e.to_string())?
                    .to_string_lossy()
            ),
            None => Value::Null,
        },
    )
}

pub fn pick_files(app: &tauri::AppHandle, service: &Service) -> Result<Value> {
    Ok(json!(
        app.dialog()
            .file()
            .set_title(service.tr("選擇要上傳的檔案", "Choose files to upload"))
            .blocking_pick_files()
            .unwrap_or_default()
            .into_iter()
            .map(|p| p
                .into_path()
                .map(|p| p.to_string_lossy().into_owned())
                .map_err(|e| e.to_string()))
            .collect::<Result<Vec<_>>>()?
    ))
}

pub fn pick_folder(app: &tauri::AppHandle, service: &Service) -> Result<Value> {
    Ok(
        match app
            .dialog()
            .file()
            .set_title(service.tr("選擇資料夾", "Choose folder"))
            .blocking_pick_folder()
        {
            Some(path) => json!(
                path.into_path()
                    .map_err(|e| e.to_string())?
                    .to_string_lossy()
            ),
            None => Value::Null,
        },
    )
}

pub fn import_custom_app(app: &tauri::AppHandle, service: &Service) -> Result<Value> {
    let Some(file) = app
        .dialog()
        .file()
        .set_title(service.tr("匯入 App 定義", "Import App definition"))
        .add_filter(service.tr("App 定義", "App definition"), &["json"])
        .blocking_pick_file()
    else {
        return Ok(Value::Null);
    };
    service.custom_import_file(&file.into_path().map_err(|e| e.to_string())?)
}

pub fn export_custom_app(
    app: &tauri::AppHandle,
    service: &Service,
    payload: &Value,
) -> Result<Value> {
    let definition = service.custom_export(payload)?;
    let Some(file) = app
        .dialog()
        .file()
        .set_title(service.tr("匯出 App 定義", "Export App definition"))
        .set_file_name("custom-app.json")
        .add_filter(service.tr("App 定義", "App definition"), &["json"])
        .blocking_save_file()
    else {
        return Ok(json!(false));
    };
    service.write_custom_definition(&definition, &file.into_path().map_err(|e| e.to_string())?)?;
    Ok(json!(true))
}
