use std::process::Command;

use anyhow::Result;
use tokio::sync::{mpsc, watch};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};
use winit::application::ApplicationHandler;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
use winit::window::WindowId;

use crate::auth::{generate_sync_key, normalize_key, format_key};
use crate::config::{Config, Role};
use crate::engine::{EngineCommand, EngineStatus};

const TRAY_ICON_PNG: &[u8] = include_bytes!("../assets/tray-icon.png");

#[derive(Debug)]
enum UiEvent {
    Menu(MenuEvent),
    Status(EngineStatus),
}

struct TrayMenuItems {
    status: MenuItem,
    last_sync: MenuItem,
    open_folder: MenuItem,
    sync_now: MenuItem,
    copy_key: MenuItem,
    set_key: MenuItem,
    toggle_pause: MenuItem,
    skillpass_future: MenuItem,
    quit: MenuItem,
}

struct FilePassTrayApp {
    cfg: Config,
    cmd_tx: mpsc::Sender<EngineCommand>,
    restart_requested: bool,
    tray: Option<TrayIcon>,
    items: TrayMenuItems,
}

impl FilePassTrayApp {
    fn new(cfg: Config, cmd_tx: mpsc::Sender<EngineCommand>) -> Self {
        let items = TrayMenuItems {
            status: MenuItem::new("FilePass — Indítás…", false, None),
            last_sync: MenuItem::new("Utolsó szinkron: még nem volt", false, None),
            open_folder: MenuItem::new(
                format!("Mappa megnyitása ({})", cfg.sync_dir.display()),
                true,
                None,
            ),
            sync_now: MenuItem::new("Szinkronizálás most", true, None),
            copy_key: MenuItem::new("Kulcs másolása", true, None),
            set_key: MenuItem::new("Kulcs beállítása / cseréje…", true, None),
            toggle_pause: MenuItem::new("Szüneteltetés", true, None),
            skillpass_future: MenuItem::new("SkillPass.ID belépés (hamarosan)", false, None),
            quit: MenuItem::new("Kilépés", true, None),
        };
        Self {
            cfg,
            cmd_tx,
            restart_requested: false,
            tray: None,
            items,
        }
    }

    fn load_icon() -> Result<Icon> {
        let img = image::load_from_memory(TRAY_ICON_PNG)?.into_rgba8();
        let (width, height) = img.dimensions();
        let icon = Icon::from_rgba(img.into_raw(), width, height)?;
        Ok(icon)
    }

    fn apply_status(&self, st: &EngineStatus) {
        let _ = self
            .items
            .status
            .set_text(format!("FilePass — {}", st.state_label));
        let last = st
            .last_sync
            .as_deref()
            .unwrap_or("még nem volt");
        let _ = self
            .items
            .last_sync
            .set_text(format!("Utolsó szinkron: {last}"));
        let pause_label = if st.paused {
            "Folytatás"
        } else {
            "Szüneteltetés"
        };
        let _ = self.items.toggle_pause.set_text(pause_label);
        if let Some(tray) = &self.tray
            && !st.endpoint_id.is_empty()
        {
            let short_id = &st.endpoint_id[..8.min(st.endpoint_id.len())];
            let _ = tray.set_tooltip(Some(format!(
                "FilePass ({}) | {} | ID: {short_id}…",
                self.cfg.key, st.state_label
            )));
        }
    }
}

impl ApplicationHandler<UiEvent> for FilePassTrayApp {
    fn resumed(&mut self, _event_loop: &ActiveEventLoop) {
        if self.tray.is_some() {
            return;
        }
        let menu = Menu::new();
        let _ = menu.append(&self.items.status);
        let _ = menu.append(&self.items.last_sync);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&self.items.open_folder);
        let _ = menu.append(&self.items.sync_now);
        let _ = menu.append(&self.items.copy_key);
        let _ = menu.append(&self.items.set_key);
        let _ = menu.append(&self.items.toggle_pause);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&self.items.skillpass_future);
        let _ = menu.append(&self.items.quit);

        let mut builder = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip(format!("FilePass ({})", self.cfg.key));

        if let Ok(icon) = Self::load_icon() {
            builder = builder.with_icon(icon);
        }

        match builder.build() {
            Ok(tray) => self.tray = Some(tray),
            Err(e) => eprintln!("[tray] Failed to build macOS tray icon: {e}"),
        }
    }

    fn window_event(&mut self, _el: &ActiveEventLoop, _id: WindowId, _ev: winit::event::WindowEvent) {}

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UiEvent) {
        match event {
            UiEvent::Status(st) => self.apply_status(&st),
            UiEvent::Menu(ev) => {
                let id = ev.id;
                if id == self.items.open_folder.id() {
                    let _ = Command::new("open").arg(&self.cfg.sync_dir).spawn();
                } else if id == self.items.sync_now.id() {
                    let _ = self.cmd_tx.try_send(EngineCommand::SyncNow);
                } else if id == self.items.copy_key.id() {
                    copy_to_clipboard(&self.cfg.key);
                    notify_macos("FilePass", &format!("Szinkron kulcs kimásolva:\n{}", self.cfg.key));
                } else if id == self.items.set_key.id() {
                    if let Some(updated) = prompt_change_key(&self.cfg) {
                        self.cfg = updated;
                        self.restart_requested = true;
                        let _ = self.cmd_tx.try_send(EngineCommand::Shutdown);
                        event_loop.exit();
                    }
                } else if id == self.items.toggle_pause.id() {
                    let _ = self.cmd_tx.try_send(EngineCommand::TogglePause);
                } else if id == self.items.quit.id() {
                    let _ = self.cmd_tx.try_send(EngineCommand::Shutdown);
                    event_loop.exit();
                }
            }
        }
    }
}

pub fn run_tray_loop(
    cfg: Config,
    cmd_tx: mpsc::Sender<EngineCommand>,
    mut status_rx: watch::Receiver<EngineStatus>,
) -> Result<bool> {
    let mut builder = EventLoop::<UiEvent>::with_user_event();
    builder.with_activation_policy(ActivationPolicy::Accessory);
    let event_loop = builder.build()?;
    event_loop.set_control_flow(ControlFlow::Wait);

    let proxy = event_loop.create_proxy();
    let menu_proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(move |ev| {
        let _ = menu_proxy.send_event(UiEvent::Menu(ev));
    }));

    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("status forwarder runtime");
        rt.block_on(async move {
            let initial = status_rx.borrow().clone();
            let _ = proxy.send_event(UiEvent::Status(initial));
            while status_rx.changed().await.is_ok() {
                let latest = status_rx.borrow().clone();
                if proxy.send_event(UiEvent::Status(latest)).is_err() {
                    break;
                }
            }
        });
    });

    let mut app = FilePassTrayApp::new(cfg, cmd_tx);
    event_loop.run_app(&mut app)?;
    Ok(app.restart_requested)
}

pub fn copy_to_clipboard(text: &str) {
    use std::io::Write;
    if let Ok(mut child) = Command::new("pbcopy")
        .stdin(std::process::Stdio::piped())
        .spawn()
    {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
        let _ = child.wait();
    }
}

pub fn notify_macos(title: &str, body: &str) {
    let escaped_body = body.replace('"', "\\\"").replace('\n', " ");
    let escaped_title = title.replace('"', "\\\"");
    let script = format!("display notification \"{escaped_body}\" with title \"{escaped_title}\"");
    let _ = Command::new("osascript").args(["-e", &script]).spawn();
}

fn prompt_change_key(cfg: &Config) -> Option<Config> {
    let script = format!(
        "display dialog \"Add meg a másik gép FilePass kulcsát, vagy hagyd üresen új kulcs generálásához:\" default answer \"{}\" with title \"FilePass kulcs beállítása\" buttons {{\"Mégse\", \"Új generálása\", \"Mentés\"}} default button \"Mentés\"",
        cfg.key
    );
    let out = Command::new("osascript").args(["-e", &script]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let button = stdout
        .split("button returned:")
        .nth(1)
        .and_then(|s| s.split(',').next())
        .map(str::trim)
        .unwrap_or("");

    let mut next = cfg.clone();
    if button == "Új generálása" {
        let new_key = generate_sync_key();
        next.normalized_key = normalize_key(&new_key).ok()?;
        next.key = new_key;
        next.role = Role::Host;
    } else if button == "Mentés" {
        let raw = stdout
            .split("text returned:")
            .nth(1)
            .map(str::trim)
            .unwrap_or("");
        if raw.is_empty() {
            let new_key = generate_sync_key();
            next.normalized_key = normalize_key(&new_key).ok()?;
            next.key = new_key;
            next.role = Role::Host;
        } else {
            let norm = normalize_key(raw).ok()?;
            next.key = format_key(&norm);
            next.normalized_key = norm;
            next.role = Role::Peer;
        }
    } else {
        return None;
    }

    if next.save_env().is_ok() {
        copy_to_clipboard(&next.key);
        notify_macos("FilePass", &format!("Új kulcs mentve és másolva: {}", next.key));
        Some(next)
    } else {
        None
    }
}
