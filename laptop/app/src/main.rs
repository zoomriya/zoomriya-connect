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
//! | Pair with a box… | A window: the short code, or forgetting the box |
//! | Uninstall ZOOMRIYA Connect… | A window: the box forgets this laptop, then the app and all it keeps are removed |
//! | Quit ZOOMRIYA Connect | |
//!
//! Starting the app, from its shortcut or the menu, opens ZOOMRIYA in the
//! browser once it is paired; starting it again while it runs, or clicking
//! it in the Dock or Launchpad, does the same from the copy already running
//! (the browser may have been closed). Quit ends it.
//!
//! Once paired, the laptop also trusts the box's certificate authority, so the
//! box's own addresses open without a warning ([`zoomriya_laptop::trust`]);
//! forgetting the box and uninstalling remove it again.
//!
//! `zoomriya --uninstall` does the same without the app itself: the
//! uninstallers run it (Windows `windows/hooks.nsh`, Linux `linux/prerm.sh`).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod words;

use std::{path::Path, sync::Arc, time::Duration};

use serde::Serialize;
use tauri::{
    AppHandle, Manager, RunEvent, State, WebviewUrl, WebviewWindowBuilder, Wry,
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

/// The browser server while the laptop is paired.
struct Running {
    client: Arc<Client>,
    server: Arc<Server<ToTheBox>>,
    task: JoinHandle<()>,
}

/// What the app keeps.
struct App {
    store: Store,
    words: &'static Words,
    running: tokio::sync::Mutex<Option<Running>>,
    status: MenuItem<Wry>,
}

impl App {
    fn say(&self, text: &str) {
        let _ = self.status.set_text(text);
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

    /// Trusts the box's certificate authority on this laptop, so the box's
    /// own addresses open without a warning too. Asks once per authority.
    async fn trust(&self) {
        let client = self.running.lock().await.as_ref().map(|r| r.client.clone());
        if let Some(c) = client
            && let Err(e) = zoomriya_laptop::trust::trust_box(&self.store, &ToTheBox(c)).await
        {
            warn!("trusting the box: {e:#}");
        }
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
        let client = self.running.lock().await.as_ref().map(|r| r.client.clone());
        match client {
            None => self.say(self.words.not_paired),
            Some(c) => {
                let up = c.connection().await.is_ok();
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

fn show_uninstall_window(app: &AppHandle) {
    let title = app.state::<Arc<App>>().words.uninstall_title;
    show_window(app, "uninstall", title);
}

/// One of the two windows: `pair` or `uninstall`, the page's part to show.
fn show_window(app: &AppHandle, label: &str, title: &str) {
    if let Some(w) = app.get_webview_window(label) {
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    let page = WebviewUrl::App(format!("index.html#{label}").into());
    if let Err(e) = WebviewWindowBuilder::new(app, label, page)
        .title(title)
        .inner_size(440.0, 340.0)
        .resizable(false)
        .center()
        .build()
    {
        warn!("pairing window: {e}");
    }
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
    words: &'static Words,
}

/// What the pairing window shows.
#[tauri::command]
async fn info(app: State<'_, Arc<App>>) -> Result<Info, String> {
    Ok(Info {
        paired: app.store.paired().ok().flatten().is_some(),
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
    app.trust().await;
    Ok(())
}

/// Forgets the box, and has the box forget this laptop. Returns whether
/// the box could be told.
#[tauri::command]
async fn forget(app: State<'_, Arc<App>>) -> Result<bool, String> {
    let client = app.running.lock().await.as_ref().map(|r| r.client.clone());
    let told = zoomriya_laptop::unpair(&app.store, client)
        .await
        .map_err(|e| e.to_string())?;
    app.stop().await;
    app.say(app.words.not_paired);
    Ok(told)
}

/// Uninstalls: the box forgets this laptop, then the app and everything it
/// keeps are removed, and it quits.
#[tauri::command]
async fn uninstall(app: State<'_, Arc<App>>, handle: AppHandle) -> Result<(), String> {
    let client = app.running.lock().await.as_ref().map(|r| r.client.clone());
    if let Err(e) = zoomriya_laptop::unpair(&app.store, client).await {
        warn!("unpairing: {e:#}");
    }
    app.stop().await;
    let store = app.store.clone();
    let removed = async_runtime::spawn_blocking(move || remove_app(&store))
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r.map_err(|e| format!("{e:#}")));
    if let Err(e) = removed {
        warn!("removing the app: {e}");
        return Err(app.words.uninstall_failed.into());
    }
    handle.exit(0);
    Ok(())
}

/// Removes the app and what it keeps, the way this system does. Windows'
/// uninstaller and the Linux packages' script delete the data themselves,
/// once this app has quit: Windows cannot delete files that Tor still holds.
/// A Mac's app goes to the Trash, an AppImage is deleted.
fn remove_app(store: &Store) -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    if cfg!(target_os = "macos") {
        let bundle = exe
            .ancestors()
            .find(|p| p.extension().is_some_and(|e| e == "app"))
            .ok_or_else(|| anyhow::anyhow!("not in an app bundle"))?;
        store.remove_all()?;
        return to_trash(bundle);
    }
    if cfg!(windows) {
        let uninstaller = exe.with_file_name("uninstall.exe");
        anyhow::ensure!(uninstaller.is_file(), "no uninstaller");
        // Silent: it closes this app, then runs `zoomriya --uninstall`.
        std::process::Command::new(uninstaller).arg("/S").spawn()?;
        return Ok(());
    }
    if let Some(image) = std::env::var_os("APPIMAGE") {
        store.remove_all()?;
        return Ok(std::fs::remove_file(image)?);
    }
    if exe.starts_with("/usr") {
        // The package's script closes this app, then cleans up for each user.
        let remove: &[&str] = if Path::new("/usr/bin/dpkg").exists() {
            &["dpkg", "--remove", PACKAGE]
        } else {
            &["rpm", "--erase", PACKAGE]
        };
        let ok = std::process::Command::new("pkexec")
            .args(remove)
            .status()?
            .success();
        anyhow::ensure!(ok, "the package was not removed");
    }
    Ok(())
}

/// The Linux package's name, in both the .deb and the .rpm.
const PACKAGE: &str = "zoomriya-connect";

#[cfg(target_os = "macos")]
fn to_trash(path: &Path) -> anyhow::Result<()> {
    use objc2_foundation::{NSFileManager, NSString, NSURL};
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    NSFileManager::defaultManager()
        .trashItemAtURL_resultingItemURL_error(&url, None)
        .map_err(|e| anyhow::anyhow!("{}", e.localizedDescription()))
}

#[cfg(not(target_os = "macos"))]
fn to_trash(_: &Path) -> anyhow::Result<()> {
    anyhow::bail!("only on a Mac")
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
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "ZOOMRIYA Connect");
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
    #[cfg(any(windows, target_os = "macos"))]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _, _| {
        open(app, Site::Apps)
    }));

    let app = builder
        .invoke_handler(tauri::generate_handler![info, pair, forget, uninstall])
        .setup(move |app| {
            // In the menu bar only: no Dock icon, also when run unpackaged.
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            let dir = default_dir()?;
            let status = MenuItem::with_id(app, "status", words.looking, false, None::<&str>)?;
            let menu = Menu::with_items(
                app,
                &[
                    &status,
                    &PredefinedMenuItem::separator(app)?,
                    &MenuItem::with_id(app, "open", words.open, true, None::<&str>)?,
                    &MenuItem::with_id(app, "desktop", words.open_desktop, true, None::<&str>)?,
                    &PredefinedMenuItem::separator(app)?,
                    &MenuItem::with_id(app, "pair", words.pair, true, None::<&str>)?,
                    &MenuItem::with_id(app, "uninstall", words.uninstall, true, None::<&str>)?,
                    &MenuItem::with_id(app, "quit", words.quit, true, None::<&str>)?,
                ],
            )?;
            let mut tray = TrayIconBuilder::with_id("zoomriya")
                .tooltip("ZOOMRIYA Connect")
                .menu(&menu)
                .show_menu_on_left_click(true)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "open" => open(app, Site::Apps),
                    "desktop" => open(app, Site::Desktop),
                    "pair" => show_pair_window(app),
                    "uninstall" => show_uninstall_window(app),
                    "quit" => app.exit(0),
                    _ => {}
                });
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
            });
            app.manage(state.clone());
            let handle = app.handle().clone();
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
                    // On its own: the system may wait for the person.
                    let s = state.clone();
                    async_runtime::spawn(async move { s.trust().await });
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
        // Closing the pairing window keeps the app in the tray; Quit ends it.
        if let RunEvent::ExitRequested { api, code, .. } = event
            && code.is_none()
        {
            api.prevent_exit();
        }
    });
    std::process::ExitCode::SUCCESS
}
