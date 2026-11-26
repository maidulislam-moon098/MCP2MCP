#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod environment;
mod presence;
mod setup;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Mutex, time::Duration};
use tauri::{Manager, State};
#[derive(Default)]
struct Connection {
    dir: Mutex<Option<PathBuf>>,
}
fn directory(state: &Connection) -> Result<PathBuf, String> {
    state
        .dir
        .lock()
        .map_err(|e| e.to_string())?
        .clone()
        .ok_or("Connect to a device directory first".into())
}
async fn request(dir: PathBuf, command: Value) -> Result<Value, String> {
    let endpoint: Value = serde_json::from_slice(
        &std::fs::read(dir.join("daemon.json")).map_err(|_| "Daemon is not running")?,
    )
    .map_err(|e| e.to_string())?;
    let url = endpoint["url"].as_str().ok_or("Invalid daemon endpoint")?;
    let parsed = reqwest::Url::parse(url).map_err(|e| e.to_string())?;
    if parsed.scheme() != "http" || parsed.host_str() != Some("127.0.0.1") {
        return Err("Invalid local daemon address".into());
    }
    let token = std::fs::read_to_string(dir.join("human.token")).map_err(|e| e.to_string())?;
    let response: Value = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?
        .post(format!("{url}/rpc"))
        .bearer_auth(token)
        .json(&command)
        .send()
        .await
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    if let Some(error) = response["error"].as_str() {
        return Err(error.into());
    }
    Ok(response["ok"].clone())
}
#[tauri::command]
async fn connect(path: String, state: State<'_, Connection>) -> Result<Value, String> {
    let dir = std::fs::canonicalize(path).map_err(|e| e.to_string())?;
    *state.dir.lock().map_err(|e| e.to_string())? = Some(dir.clone());
    request(dir, json!({"op":"status"})).await
}
#[tauri::command]
async fn rpc(command: Value, state: State<'_, Connection>) -> Result<Value, String> {
    request(directory(&state)?, command).await
}
fn executable(path: String) -> Result<PathBuf, String> {
    if !path.trim().is_empty() {
        let p = PathBuf::from(path);
        if !p.is_absolute() || !p.is_file() {
            return Err("Fabric executable must be an existing absolute path".into());
        }
        return Ok(p);
    }
    let sibling = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name(if cfg!(windows) {
            "fabric.exe"
        } else {
            "fabric"
        });
    if sibling.is_file() {
        Ok(sibling)
    } else {
        Err("Enter the absolute path to the fabric executable".into())
    }
}
#[tauri::command]
async fn initialize(
    path: String,
    name: String,
    port: u16,
    binary: String,
    state: State<'_, Connection>,
) -> Result<Value, String> {
    let exe = executable(binary)?;
    let out = tokio::process::Command::new(exe)
        .args([
            "--data-dir",
            &path,
            "init",
            "--name",
            &name,
            "--port",
            &port.to_string(),
        ])
        .output()
        .await
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into());
    }
    *state.dir.lock().map_err(|e| e.to_string())? = Some(PathBuf::from(path));
    serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())
}
#[tauri::command]
async fn start(
    path: String,
    binary: String,
    state: State<'_, Connection>,
) -> Result<Value, String> {
    let dir = std::fs::canonicalize(path).map_err(|e| e.to_string())?;
    *state.dir.lock().map_err(|e| e.to_string())? = Some(dir.clone());
    if let Ok(status) = request(dir.clone(), json!({"op":"status"})).await {
        if status["version"] == env!("CARGO_PKG_VERSION") {
            return Ok(status);
        }
        if status["running"].as_u64().unwrap_or(1) > 0
            || status["terminals_running"].as_u64().unwrap_or(0) > 0
        {
            return Err("An older connection service has active work. Finish it, then reopen the updated app.".into());
        }
        request(
            dir.clone(),
            json!({"op":"fabric","action":"daemon_stop","args":{}}),
        )
        .await?;
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if request(dir.clone(), json!({"op":"status"})).await.is_err() {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("desktop-daemon.log"))
        .map_err(|e| e.to_string())?;
    let mut child = tokio::process::Command::new(executable(binary)?)
        .arg("--data-dir")
        .arg(&dir)
        .arg("serve")
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log)
        .spawn()
        .map_err(|e| e.to_string())?;
    for _ in 0..50 {
        if child.try_wait().map_err(|e| e.to_string())?.is_some() {
            return Err(
                "Daemon exited. Inspect desktop-daemon.log in the device directory.".into(),
            );
        }
        if let Ok(status) = request(dir.clone(), json!({"op":"status"})).await {
            return Ok(status);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err("Daemon startup timed out; inspect desktop-daemon.log".into())
}
#[tauri::command]
fn hide_to_tray(app: tauri::AppHandle) {
    presence::hide_window_to_tray(&app);
}

fn main() {
    tauri::Builder::default()
        .manage(Connection::default())
        .setup(presence::install)
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event
                && window.app_handle().tray_by_id("fabric").is_some()
            {
                api.prevent_close();
                presence::hide_window_to_tray(window.app_handle());
            }
        })
        .invoke_handler(tauri::generate_handler![
            connect,
            rpc,
            initialize,
            start,
            hide_to_tray,
            setup::setup_defaults,
            environment::connection_check,
            environment::automatic_connection,
            environment::login_start,
            setup::choose_project,
            setup::add_project,
            setup::quick_setup,
            setup::restart_device,
            setup::pairing_code,
            setup::pairing_preview,
            setup::pairing_accept,
            setup::register_agent
        ])
        .run(tauri::generate_context!())
        .expect("mcp2mcp desktop failed");
}

#[cfg(all(test, feature = "custom-protocol"))]
mod packaged_assets {
    #[test]
    fn embeds_the_automatic_pairing_frontend() {
        let context: tauri::Context<tauri::Wry> = tauri::generate_context!();
        let setup = context
            .assets()
            .get(&"/setup.js".into())
            .expect("setup UI embedded");
        let setup = std::str::from_utf8(&setup).unwrap();
        assert!(setup.contains("FABRIC3"));
        assert!(setup.contains("has-pair-request"));
        let css = context
            .assets()
            .get(&"/style.css".into())
            .expect("UI stylesheet embedded");
        assert!(
            std::str::from_utf8(&css)
                .unwrap()
                .contains(".verification-code")
        );
    }
}
