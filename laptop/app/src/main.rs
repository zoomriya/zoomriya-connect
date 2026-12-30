//! ZOOMRIYA Connect, the laptop app: in the menu bar or system tray, it only connects
//! the laptop to the box. Everything else happens in the laptop's own
//! browser, at `zoomriya.localhost:7480` (the apps) and
//! `zoomriyabox.localhost:7480` (Box Desktop).
//!
//! | Menu | What |
//! |---|---|
//! | Connected to your box / Looking for your box… | How it is now |
//! | Open ZOOMRIYA | The apps, in the default browser |
//! | Open Box Desktop | Box Desktop, in the default browser |
//! | Pair with a box | While not paired. A window: the short code |
//! | Unpair from this box | While paired. The system asks for the password first ([`confirm`]) |
//! | Quit ZOOMRIYA Connect | |
//! | Version … | This app's |
//!
//! A desktop that shows no tray icons (GNOME, as it comes) gets the same menu
//! as a normal window, with the app's icon in the dock. As with any other app,
//! closing it quits, and the system's software app uninstalls it
//! (`linux/com.zoomriya.laptop.metainfo.xml` lists it there).
//!
//! Starting the app, from its shortcut or the menu, opens ZOOMRIYA in the
//! browser once it is paired; starting it again while it runs, or clicking
//! it in the Dock or Launchpad, does the same from the copy already running
//! (the browser may have been closed). Quit ends it.
//!
//! It is uninstalled as any other app is, by the store or the system.
//! `zoomriya --uninstall` has the box forget this laptop and deletes what the
//! app keeps: the uninstallers run it (Windows `windows/hooks.nsh`, Linux `linux/prerm.sh`).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod confirm;
mod words;

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use serde::Serialize;
use tauri::{
    AppHandle, Manager, RunEvent, State, WebviewUrl, WebviewWindowBuilder, WindowEvent, Wry,
    async_runtime::{self, JoinHandle},
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::TrayIconBuilder,
};
use tracing::warn;
use tracing_subscriber::fmt::writer::MakeWriterExt as _;
use words::Words;
use zoomriya_laptop::{
    Client, PairError, ToTheBox, Trouble,
    serve::{PORT, Server, Site},
    store::{Store, default_dir},
};

/// This app's version, as its installer has it.
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The browser server while the laptop is paired.
struct Running {
    client: Arc<Client>,
    server: Arc<Server<ToTheBox>>,
    task: JoinHandle<()>,
}

/// How unpairing went.
#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
enum Unpaired {
    Cancelled,
    Told,
    /// Forgotten here only: the box could not be reached.
    NotTold,
}

/// What the app keeps.
struct App {
    store: Store,
    words: &'static Words,
    running: tokio::sync::Mutex<Option<Running>>,
    status: MenuItem<Wry>,
    /// Pair with a box, or Unpair from this box.
    pairing: MenuItem<Wry>,
    /// What `status` says, for the window, and whether the box answers.
    said: Mutex<(String, bool)>,
    /// While unpairing, that is what `status` says.
    unpairing: AtomicBool,
}

impl App {
    fn say(&self, text: &str) {
        let _ = self.status.set_text(text);
        if let Ok(mut said) = self.said.lock() {
            *said = (text.to_owned(), text == self.words.connected);
        }
    }

    fn paired(&self) -> bool {
        self.store.paired().ok().flatten().is_some()
    }

    /// Asks for the password, then forgets the box, and has the box forget
    /// this laptop.
    async fn unpair(&self) -> anyhow::Result<Unpaired> {
        let why = self.words.unpair;
        if !async_runtime::spawn_blocking(move || confirm::confirm(why)).await?? {
            return Ok(Unpaired::Cancelled);
        }
        self.unpairing.store(true, Ordering::Relaxed);
        self.say(self.words.unpairing);
        let client = self.running.lock().await.as_ref().map(|r| r.client.clone());
        let told = zoomriya_laptop::unpair(&self.store, client).await;
        self.unpairing.store(false, Ordering::Relaxed);
        let told = told?;
        self.say(self.words.not_paired);
        let _ = self.pairing.set_text(self.words.pair);
        self.stop().await;
        Ok(if told {
            Unpaired::Told
        } else {
            Unpaired::NotTold
        })
    }

    /// Starts serving the paired box to the browser.
    async fn start(&self) -> anyhow::Result<()> {
        let mut slot = self.running.lock().await;
        if slot.is_some() {
            return Ok(());
        }
        let (client, server) = zoomriya_laptop::server(&self.store, PORT).await?;
        let listeners = match server.bind().await {
            Ok(l) => l,
            Err(e) => {
                client.close().await;
                return Err(e);
            }
        };
        let task = async_runtime::spawn(server.clone().serve(listeners));
        *slot = Some(Running {
            client,
            server,
            task,
        });
        Ok(())
    }

    async fn stop(&self) {
        if let Some(r) = self.running.lock().await.take() {
            r.task.abort();
            r.client.close().await;
        }
    }

    /// A launch link for `site`, if the laptop is paired.
    async fn launch(&self, site: Site) -> Option<String> {
        let slot = self.running.lock().await;
        slot.as_ref()
            .and_then(|r| r.server.launch_url(site, "/").ok())
    }

    /// Reaches the box now, and says how it went.
    async fn check(&self) {
        let _ = self.pairing.set_text(if self.paired() {
            self.words.unpair
        } else {
            self.words.pair
        });
        let client = self.running.lock().await.as_ref().map(|r| r.client.clone());
        match client {
            None => self.say(self.words.not_paired),
            Some(c) => {
                let up = c.connection().await.is_ok();
                if self.unpairing.load(Ordering::Relaxed) {
                    return;
                }
                self.say(match (up, c.trouble()) {
                    (true, _) => self.words.connected,
                    (_, None) => self.words.looking,
                    (_, Some(Trouble::Network)) => self.words.trouble_network,
                    (_, Some(Trouble::Box)) => self.words.trouble_box,
                    (_, Some(Trouble::Path)) => self.words.trouble_path,
                });
            }
        }
    }
}

fn show_pair_window(app: &AppHandle) {
    let title = app.state::<Arc<App>>().words.title;
    show_window(app, "pair", title);
}

/// The tray's Pair with a box, or Unpair from this box.
fn pair_or_unpair(app: &AppHandle) {
    let a = app.state::<Arc<App>>().inner().clone();
    if !a.paired() {
        return show_pair_window(app);
    }
    let handle = app.clone();
    async_runtime::spawn(async move {
        match a.unpair().await {
            // Says where to remove this laptop on the box.
            Ok(Unpaired::NotTold) => show_window(&handle, "untold", a.words.title),
            Ok(_) => {}
            Err(e) => warn!("unpairing: {e:#}"),
        }
    });
}

/// One of the windows: `main`, `pair` or `untold`, the page's part to show.
fn show_window(app: &AppHandle, label: &str, title: &str) {
    if let Some(w) = app.get_webview_window(label) {
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    let page = WebviewUrl::App(format!("index.html#{label}").into());
    if let Err(e) = WebviewWindowBuilder::new(app, label, page)
        .title(title)
        .inner_size(440.0, if label == "main" { 330.0 } else { 370.0 })
        .resizable(false)
        .center()
        .build()
    {
        warn!("pairing window: {e}");
    }
}

/// Whether this desktop shows tray icons. macOS and Windows always do.
#[cfg(target_os = "linux")]
fn has_tray() -> bool {
    use gio::prelude::*;
    let ask = || -> Result<bool, gio::glib::Error> {
        let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)?;
        let answer = bus.call_sync(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "NameHasOwner",
            Some(&("org.kde.StatusNotifierWatcher",).to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            2000,
            gio::Cancellable::NONE,
        )?;
        Ok(answer.child_value(0).get().unwrap_or(false))
    };
    ask().unwrap_or(false)
}

#[cfg(not(target_os = "linux"))]
fn has_tray() -> bool {
    true
}

/// What the tray's menu and the window's buttons do.
fn act(app: &AppHandle, what: &str) {
    match what {
        "open" => open(app, Site::Apps),
        "desktop" => open(app, Site::Desktop),
        "pair" => pair_or_unpair(app),
        "quit" => app.exit(0),
        _ => {}
    }
}

/// A button of the window.
#[tauri::command]
async fn press(app: AppHandle, what: String) {
    act(&app, &what);
}

fn open(app: &AppHandle, site: Site) {
    let a = app.state::<Arc<App>>().inner().clone();
    let handle = app.clone();
    async_runtime::spawn(async move {
        match a.launch(site).await {
            Some(url) => {
                if let Err(e) = zoomriya_laptop::open_in_browser(&url) {
                    warn!("{e:#}");
                }
            }
            None => show_pair_window(&handle),
        }
    });
}

#[derive(Serialize)]
struct Info {
    paired: bool,
    status: String,
    connected: bool,
    version: &'static str,
    words: &'static Words,
}

/// What the pairing window shows.
#[tauri::command]
async fn info(app: State<'_, Arc<App>>) -> Result<Info, String> {
    let (status, connected) = app.said.lock().map(|s| s.clone()).unwrap_or_default();
    Ok(Info {
        paired: app.paired(),
        status,
        connected,
        version: VERSION,
        words: app.words,
    })
}

/// Pairs with the box showing `code`, then opens ZOOMRIYA.
#[tauri::command]
async fn pair(app: State<'_, Arc<App>>, code: String) -> Result<(), String> {
    let w = app.words;
    zoomriya_laptop::pair_at_home(&app.store, &code)
        .await
        .map_err(|e| {
            match e {
                PairError::NotHome => w.not_home,
                PairError::WrongCode => w.wrong_code,
                PairError::Unreachable => w.unreachable,
                PairError::Refused(_) | PairError::Broken => w.broken,
            }
            .to_string()
        })?;
    app.start().await.map_err(|_| w.broken.to_string())?;
    app.check().await;
    if let Some(url) = app.launch(Site::Apps).await {
        let _ = zoomriya_laptop::open_in_browser(&url);
    }
    Ok(())
}

/// The window's Unpair from this box.
#[tauri::command]
async fn unpair(app: State<'_, Arc<App>>) -> Result<Unpaired, String> {
    app.unpair().await.map_err(|e| {
        warn!("unpairing: {e:#}");
        app.words.unpair_failed.into()
    })
}

/// `zoomriya --uninstall`: what the uninstallers run, without a window.
/// The box forgets this laptop, then everything the app keeps is deleted,
/// once Tor has stopped and let go of its files.
fn uninstall_here() -> std::process::ExitCode {
    let removed = (|| -> anyhow::Result<bool> {
        let store = Store::new(default_dir()?);
        let rt = tokio::runtime::Runtime::new()?;
        let told = rt
            .block_on(zoomriya_laptop::unpair(&store, None))
            .unwrap_or(false);
        rt.shutdown_timeout(Duration::from_secs(5));
        store.remove_all()?;
        Ok(told)
    })();
    match removed {
        Ok(told) => {
            println!("Removed. The box forgot this laptop: {told}");
            std::process::ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e:#}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn main() -> std::process::ExitCode {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(zoomriya_laptop::LOG));
    let to = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false);
    let uninstalling = std::env::args().nth(1).as_deref() == Some("--uninstall");
    // Uninstalling deletes the folder the log is in.
    match default_dir().map(|d| zoomriya_laptop::log::Log::open(&d)) {
        Ok(Ok(log)) if !uninstalling => to
            .with_ansi(false)
            .with_writer(std::io::stderr.and(log))
            .init(),
        _ => to.init(),
    }
    zoomriya_laptop::use_crypto();
    if uninstalling {
        return uninstall_here();
    }
    tracing::info!(version = VERSION, "ZOOMRIYA Connect");
    let words = words::for_this_laptop();

    // Opening the app again opens ZOOMRIYA from the copy already running.
    #[cfg(target_os = "linux")]
    let only = match default_dir().map(|d| zoomriya_laptop::single::only(&d)) {
        Ok(Ok(Some(only))) => Some(only),
        Ok(Ok(None)) => {
            tracing::info!("already running: asked that copy to open");
            return std::process::ExitCode::SUCCESS;
        }
        Ok(Err(e)) => {
            warn!("whether the app is already running: {e}");
            None
        }
        Err(e) => {
            warn!("{e:#}");
            None
        }
    };
    let builder = tauri::Builder::default();
    #[cfg(windows)]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _, _| {
        open(app, Site::Apps)
    }));

    let app = builder
        .invoke_handler(tauri::generate_handler![info, press, pair, unpair])
        .setup(move |app| {
            // In the menu bar only: no Dock icon, also when run unpackaged.
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            let dir = default_dir()?;
            let status = MenuItem::with_id(app, "status", words.looking, false, None::<&str>)?;
            let pairing = MenuItem::with_id(app, "pair", words.pair, true, None::<&str>)?;
            let version = format!("{} {VERSION}", words.version);
            let menu = Menu::with_items(
                app,
                &[
                    &status,
                    &PredefinedMenuItem::separator(app)?,
                    &MenuItem::with_id(app, "open", words.open, true, None::<&str>)?,
                    &MenuItem::with_id(app, "desktop", words.open_desktop, true, None::<&str>)?,
                    &PredefinedMenuItem::separator(app)?,
                    &pairing,
                    &MenuItem::with_id(app, "quit", words.quit, true, None::<&str>)?,
                    &PredefinedMenuItem::separator(app)?,
                    &MenuItem::with_id(app, "version", version, false, None::<&str>)?,
                ],
            )?;
            let mut tray = TrayIconBuilder::with_id("zoomriya")
                .tooltip("ZOOMRIYA Connect")
                .menu(&menu)
                .show_menu_on_left_click(true)
                .on_menu_event(|app, event| act(app, event.id.as_ref()));
            if cfg!(target_os = "macos") {
                // The shape only: macOS colours it for a light or dark menu bar.
                tray = tray.icon_templated(tauri::include_image!("icons/menu-bar.png"));
            } else if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;

            let state = Arc::new(App {
                store: Store::new(dir),
                words,
                running: tokio::sync::Mutex::new(None),
                status,
                pairing,
                said: Mutex::new((words.looking.into(), false)),
                unpairing: AtomicBool::new(false),
            });
            app.manage(state.clone());
            let handle = app.handle().clone();
            if !has_tray() {
                show_window(&handle, "main", "ZOOMRIYA Connect");
            }
            #[cfg(target_os = "linux")]
            if let Some(only) = only {
                let handle = handle.clone();
                only.listen(move || {
                    tracing::info!("started again: opening ZOOMRIYA");
                    open(&handle, Site::Apps);
                });
            }
            async_runtime::spawn(async move {
                let paired = state.store.paired().ok().flatten().is_some();
                if !paired {
                    state.say(words.not_paired);
                    show_pair_window(&handle);
                } else if let Err(e) = state.start().await {
                    warn!("{e:#}");
                    state.say(words.already_running);
                    return;
                } else {
                    // Started by the person (it never starts on its own):
                    // what they want is ZOOMRIYA in the browser.
                    open(&handle, Site::Apps);
                }
                // Keep the connection up, so pages open at once.
                loop {
                    state.check().await;
                    tokio::time::sleep(Duration::from_secs(10)).await;
                }
            });
            Ok(())
        })
        .build(tauri::generate_context!());
    let app = match app {
        Ok(a) => a,
        Err(e) => {
            eprintln!("ZOOMRIYA Connect could not start: {e}");
            return std::process::ExitCode::FAILURE;
        }
    };
    app.run(|_app, event| {
        // A Mac tells the running copy when the app is opened again.
        #[cfg(target_os = "macos")]
        if let RunEvent::Reopen { .. } = event {
            open(_app, Site::Apps);
        }
        // The window instead of a tray icon: closing it quits.
        if let RunEvent::WindowEvent {
            label,
            event: WindowEvent::Destroyed,
            ..
        } = &event
            && label == "main"
        {
            _app.exit(0);
        }
        // Closing the pairing window keeps the app in the tray; Quit ends it.
        if let RunEvent::ExitRequested { api, code, .. } = event
            && code.is_none()
        {
            api.prevent_exit();
        }
    });
    std::process::ExitCode::SUCCESS
}
