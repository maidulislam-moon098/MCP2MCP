//! Taskbar / Menu Bar resident presence with dynamic state icons and section routing.
use std::{collections::HashSet, time::Duration};
use tauri::{
    Emitter, Manager,
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::TrayIconBuilder,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum TrayState {
    Offline,
    Ready,
    Working,
    Attention,
}

/// The woven mcp2mcp mark as one alpha value per pixel of a 22×22 template
/// image: two weft and two warp threads, 3 px wide, crossing over and under.
fn weave_alpha(x: i32, y: i32) -> u8 {
    const LINES: [i32; 2] = [8, 14];
    let weft = LINES.iter().find(|&&c| (y - c).abs() <= 1).copied();
    let warp = LINES.iter().find(|&&c| (x - c).abs() <= 1).copied();
    let on_weft = weft.is_some() && (3..=19).contains(&x);
    let on_warp = warp.is_some() && (3..=19).contains(&y);
    // Soften the four corners of each thread end so the ends read as rounded.
    let end_corner = |along: i32, across: i32| (along == 3 || along == 19) && across != 0;
    // Crossings alternate: the warp lies over at (8,8) and (14,14), the weft at the others.
    let warp_over = |wx: i32, wy: i32| wx == wy;
    // A 1 px gap either side of whichever thread lies on top.
    for wy in LINES {
        for wx in LINES {
            if warp_over(wx, wy) && on_weft && weft == Some(wy) && (x - wx).abs() == 2 {
                return 0;
            }
            if !warp_over(wx, wy) && on_warp && warp == Some(wx) && (y - wy).abs() == 2 {
                return 0;
            }
        }
    }
    if on_weft {
        return if end_corner(x, y - weft.unwrap_or(0)) { 110 } else { 255 };
    }
    if on_warp {
        return if end_corner(y, x - warp.unwrap_or(0)) { 110 } else { 255 };
    }
    0
}

fn render_tray_icon(state: TrayState) -> tauri::image::Image<'static> {
    let mut rgba = vec![0u8; 22 * 22 * 4];
    for y in 0i32..22 {
        for x in 0i32..22 {
            let mut alpha = weave_alpha(x, y);
            match state {
                TrayState::Ready => {}
                // Faded weave: the service is not reachable.
                TrayState::Offline => alpha = (alpha as u16 * 2 / 5) as u8,
                // A solid dot at the lower right: an agent task is running.
                TrayState::Working => {
                    let d = (x - 18).pow(2) + (y - 18).pow(2);
                    if d <= 6 {
                        alpha = 255;
                    } else if d <= 12 {
                        alpha = 0;
                    }
                }
                // A dot at the upper right: something needs your decision.
                TrayState::Attention => {
                    let d = (x - 18).pow(2) + (y - 4).pow(2);
                    if d <= 6 {
                        alpha = 255;
                    } else if d <= 12 {
                        alpha = 0;
                    }
                }
            }
            if alpha > 0 {
                let i = ((y * 22 + x) * 4) as usize;
                rgba[i..i + 4].copy_from_slice(&[255, 255, 255, alpha]);
            }
        }
    }
    tauri::image::Image::new_owned(rgba, 22, 22)
}

#[cfg(test)]
mod tray_icon {
    #[test]
    fn weave_alternates_over_and_under() {
        use super::weave_alpha;
        // Warp over weft at (8,8): the weft is cut beside the warp.
        assert_eq!(weave_alpha(6, 8), 0);
        assert_eq!(weave_alpha(8, 8), 255);
        // Weft over warp at (14,8): the warp is cut beside the weft.
        assert_eq!(weave_alpha(14, 6), 0);
        assert_eq!(weave_alpha(14, 8), 255);
        // Outside the threads stays clear.
        assert_eq!(weave_alpha(1, 1), 0);
    }
}

pub fn show_window_section(app: &tauri::AppHandle, section: &str) {
    #[cfg(target_os = "macos")]
    let _ = app.set_activation_policy(tauri::ActivationPolicy::Regular);
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
    let _ = app.emit("fabric-navigate", section);
}

pub fn hide_window_to_tray(app: &tauri::AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.hide();
    }
    #[cfg(target_os = "macos")]
    let _ = app.set_activation_policy(tauri::ActivationPolicy::Accessory);
}

pub fn install(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let status = MenuItem::with_id(
        app,
        "status",
        "● mcp2mcp — Starting…",
        false,
        None::<&str>,
    )?;
    let peers_item =
        MenuItem::with_id(app, "peers", "Paired Computers: None", false, None::<&str>)?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    let open_workspace =
        MenuItem::with_id(app, "open_workspace", "Open Workspace", true, None::<&str>)?;
    let open_terminals = MenuItem::with_id(
        app,
        "open_terminals",
        "Agent Terminals…",
        true,
        None::<&str>,
    )?;
    let open_settings =
        MenuItem::with_id(app, "open_settings", "Settings…", true, Some("CmdOrCtrl+,"))?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, "quit", "Quit mcp2mcp", true, Some("CmdOrCtrl+Q"))?;

    let menu = Menu::with_items(
        app,
        &[
            &status,
            &peers_item,
            &sep1,
            &open_workspace,
            &open_terminals,
            &open_settings,
            &sep2,
            &quit,
        ],
    )?;

    TrayIconBuilder::with_id("fabric")
        .icon(render_tray_icon(TrayState::Ready))
        .icon_as_template(true)
        .tooltip("mcp2mcp")
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "open_workspace" => show_window_section(app, "Activity"),
            "open_terminals" => show_window_section(app, "Sessions"),
            "open_settings" => show_window_section(app, "Settings"),
            "quit" => app.exit(0),
            _ => {}
        })
        .build(app)?;

    let handle = app.handle().clone();
    tauri::async_runtime::spawn(async move {
        let mut seen = HashSet::new();
        let mut last_label = String::new();
        let mut last_peers = String::new();
        let mut last_state = TrayState::Ready;

        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let dir = crate::directory(&handle.state::<crate::Connection>());
            let Ok(dir) = dir else {
                continue;
            };
            let Ok(value) = crate::request(
                dir.clone(),
                serde_json::json!({"op":"fabric","action":"collaboration_list","args":{}}),
            )
            .await
            else {
                let _ = status.set_text("○ mcp2mcp — Service offline");
                if last_state != TrayState::Offline {
                    if let Some(tray) = handle.tray_by_id("fabric") {
                        let _ = tray.set_icon(Some(render_tray_icon(TrayState::Offline)));
                    }
                    last_state = TrayState::Offline;
                }
                last_label.clear();
                continue;
            };

            let peers_val = crate::request(dir.clone(), serde_json::json!({"op":"peers"}))
                .await
                .unwrap_or_default();
            let peer_list = peers_val.as_array().cloned().unwrap_or_default();
            let online_names: Vec<String> = peer_list
                .iter()
                .filter(|p| p["connected"] == true)
                .filter_map(|p| p["name"].as_str().map(str::to_owned))
                .collect();
            let peers_text = if !online_names.is_empty() {
                format!("Connected: {}", online_names.join(", "))
            } else if !peer_list.is_empty() {
                format!("Paired: {} computer(s) (waiting)", peer_list.len())
            } else {
                "Paired Computers: None".into()
            };
            if peers_text != last_peers {
                let _ = peers_item.set_text(&peers_text);
                last_peers = peers_text;
            }

            let grants = value["collaborations"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let mut pending: Vec<_> = grants.iter().filter(|g| g["state"] == "pending").collect();
            let approvals = value["approvals"].as_array().cloned().unwrap_or_default();
            pending.extend(approvals.iter().filter(|a| a["state"] == "pending"));

            let pairing = crate::request(
                dir,
                serde_json::json!({"op":"fabric","action":"pairing_list","args":{}}),
            )
            .await
            .unwrap_or_default();
            let pairs = pairing["requests"].as_array().cloned().unwrap_or_default();
            pending.extend(
                pairs
                    .iter()
                    .filter(|p| p["approved_here"] == false && p["state"] == "needs_confirmation"),
            );

            let active = grants
                .iter()
                .filter(|g| g["state"] == "approved" || g["state"] == "paused")
                .count();

            let (next_state, label) = if !pending.is_empty() {
                (
                    TrayState::Attention,
                    format!("⚠ {} permission request(s) waiting", pending.len()),
                )
            } else if active > 0 {
                (
                    TrayState::Working,
                    format!("⚡ Working · {} active collaboration(s)", active),
                )
            } else {
                (TrayState::Ready, "● mcp2mcp — Ready".into())
            };

            if next_state != last_state {
                if let Some(tray) = handle.tray_by_id("fabric") {
                    let _ = tray.set_icon(Some(render_tray_icon(next_state)));
                    let _ = tray.set_icon_as_template(true);
                }
                last_state = next_state;
            }

            if label != last_label {
                let _ = status.set_text(&label);
                if let Some(tray) = handle.tray_by_id("fabric") {
                    let _ = tray.set_tooltip(Some(&label));
                }
                last_label = label;
            }

            for g in pending {
                if let Some(id) = g["id"].as_str()
                    && seen.insert(id.to_owned())
                {
                    show_window_section(&handle, "Activity");
                    if let Some(w) = handle.get_webview_window("main") {
                        let _ =
                            w.request_user_attention(Some(tauri::UserAttentionType::Informational));
                    }
                }
            }
        }
    });
    Ok(())
}
