//! Starting the app (`src/main/index.ts`; spec 01 PLAT-009…PLAT-036): the
//! theme before the window, the menu, the main window, reopening it from the
//! Dock, and flushing state on quit.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::App;
use nodus_core::{Dialogs, Nodus, NodusConfig, Notifications, PickFolder};

use crate::components::icon::Assets;
use crate::shell::core_shell::{self, Flags, UiShell, WindowFlags};
use crate::shell::{menus, window};
use crate::theme;

/// The windowed dialogs the core asks for: the folder picker runs on the
/// main thread, as a sheet on the main window.
struct WindowDialogs {
    requests: tokio::sync::mpsc::UnboundedSender<tokio::sync::oneshot::Sender<Option<PathBuf>>>,
}

impl Dialogs for WindowDialogs {
    fn pick_folder(&self) -> PickFolder {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let sent = self.requests.send(tx).is_ok();
        Box::pin(async move {
            if !sent {
                return None;
            }
            rx.await.ok().flatten()
        })
    }
}

/// Runs the app until it quits. `user_data` is the data folder (PLAT-003,
/// PLAT-004).
pub fn run(user_data: PathBuf) -> anyhow::Result<()> {
    // PLAT-007: off a Mac, one app per data folder; a second launch tells
    // the first and leaves with 0, before anything of its own starts.
    let second_launches = match nodus_platform::instance::acquire(&user_data) {
        nodus_platform::instance::Instance::Second => return Ok(()),
        nodus_platform::instance::Instance::First(launches) => launches,
    };
    // PLAT-002: Windows' AppUserModelID, before any window or notification.
    nodus_platform::app::set_app_user_model_id();
    // The core's own work (the login shell, later the host) runs on tokio.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .thread_name("nodus-core")
        .build()?;
    let (requests, mut picks) = tokio::sync::mpsc::unbounded_channel();
    // The window, quitting and the launch's question, as the core sees them;
    // notifications and the Dock badge are the system's. Hosts start as this
    // binary's `host` subcommand and updates come from GitHub (the defaults).
    let flags = Arc::new(WindowFlags::default());
    let (shell, shell_requests) = UiShell::new(Arc::clone(&flags));
    // A driven app (D11) keeps secrets with a password of its own, so a
    // test that saves a key or a server's token never asks the real
    // Keychain, whose prompt would land on the person's screen.
    let secrets = std::env::var_os("NODUS_AUTOMATION")
        .filter(|socket| !socket.is_empty())
        .map(|_| Arc::new(nodus_core::SafeStorage::with_mac_password(b"nodus-automation")));
    #[cfg(target_os = "macos")]
    let phones_data = user_data.clone();
    let nodus = Nodus::start(NodusConfig {
        dialogs: Some(Arc::new(WindowDialogs { requests })),
        shell: Some(Arc::new(shell)),
        notifications: Notifications::System,
        secrets,
        // 29 USAGE-003…USAGE-005: the key compiled in, and this process's
        // DO_NOT_TRACK, NODUS_AUTOMATION and CI.
        usage: Some(nodus_core::usage::Setup::from_process()),
        ..NodusConfig::new(user_data, runtime.handle().clone())
    })?;
    // 27 MOB-030: the Mac answers its paired phones, in the core's runtime,
    // when this app has phones (MOB-050).
    #[cfg(target_os = "macos")]
    let phones = {
        let _runtime = runtime.enter();
        crate::phones::start(&nodus, &phones_data)
    };

    // UI-004: the saved settings, read before the window exists.
    let settings = runtime.block_on(nodus.settings().get());
    // PLAT-066: settings are applied after every update, from whichever
    // thread; the window's side of it runs on the main thread.
    let (applied_tx, mut applied) = tokio::sync::mpsc::unbounded_channel();
    nodus.on_settings_applied(Arc::new(move |settings| {
        let _ = applied_tx.send(settings.clone());
    }));

    // The core's runtime, for UI code that starts core work needing one (terminals).
    let core_runtime = runtime.handle().clone();
    let app = gpui::application().with_assets(Assets);
    // PLAT-030: a Dock click with no window opens one.
    app.on_reopen(|cx| {
        if cx.windows().is_empty() {
            window::open_main_window(cx);
        }
    });
    app.run(move |cx: &mut App| {
        gpui::init(cx);
        theme::fonts::register(cx);
        crate::components::tooltip::init(cx);
        cx.set_global(crate::board::CoreRuntime(core_runtime));
        crate::board::init(cx);
        cx.set_global(window::Core(nodus.clone()));
        #[cfg(target_os = "macos")]
        if let Some(phones) = phones {
            cx.set_global(crate::phones::AppPhones(phones));
        }
        cx.set_global(Flags(flags));
        core_shell::serve(shell_requests, cx);
        theme::apply_preference(settings.theme, cx);
        menus::install_menus(&settings, cx);
        menus::bind_shortcuts(cx);
        crate::components::selectable::bind_keys(cx);
        crate::settings::bind_keys(cx);
        crate::board::cards::shape::bind_keys(cx);
        crate::servers::bind_keys(cx);
        crate::doc_editor::bind_keys(cx);
        menus::register_actions(&nodus, cx);
        // CAP-038: capture gets its panel window, screen, permissions and key hook.
        crate::capture::register(&nodus, cx);
        cx.spawn(async move |cx| {
            while let Some(settings) = applied.recv().await {
                cx.update(|cx| {
                    theme::apply_preference(settings.theme, cx);
                    menus::install_menus(&settings, cx);
                    if let Some(handle) = window::main_window(cx) {
                        let _ = handle.update(cx, |_, window, cx| theme::sync_window(window, cx));
                    }
                });
            }
        })
        .detach();

        // The folder picker, on the main thread.
        cx.spawn(async move |cx| {
            while let Some(reply) = picks.recv().await {
                cx.update(|cx| pick_folder(reply, cx));
            }
        })
        .detach();

        // PLAT-032: quitting writes a pending save now, docs' too (DOC-051).
        let flush = nodus.clone();
        cx.on_app_quit(move |cx| {
            crate::doc_editor::save_before_quit(cx);
            flush.shutdown();
            async {}
        })
        .detach();
        // PLAT-029, PLAT-031: closing the window keeps the app on a Mac;
        // elsewhere the last window closing quits.
        cx.on_window_closed(|cx, _| {
            let open = window::main_window(cx).is_some();
            cx.global::<Flags>().0.set_open(open);
            // CAP-175: not once capture's panel has been made.
            if cfg!(not(target_os = "macos")) && cx.windows().is_empty() && !crate::capture::PanelSlot::made(cx) {
                cx.quit();
            }
        })
        .detach();

        // PLAT-008: a second launch shows the window, once the app has
        // started; before that it's ignored.
        let started = std::rc::Rc::new(std::cell::Cell::new(false));
        if let Some(mut launches) = second_launches {
            let started = std::rc::Rc::clone(&started);
            cx.spawn(async move |cx| {
                while launches.recv().await.is_some() {
                    if started.get() {
                        cx.update(window::show_window);
                    }
                }
            })
            .detach();
        }

        // PLAT-010 steps 8–11: the sessions a running host has are adopted
        // and notifications armed before the window opens (PLAT-011). Quit
        // in HOST-102's box has already left (HOST-103).
        cx.spawn(async move |cx| {
            if nodus.launch().await.is_err() {
                return;
            }
            started.set(true);
            cx.update(|cx| {
                // HOST-102's box off a Mac may have opened it already.
                if window::main_window(cx).is_none() {
                    window::open_main_window(cx);
                }
                crate::automation::start(cx);
            });
        })
        .detach();
    });
    drop(runtime);
    Ok(())
}

/// What the folder picker answers instead of showing, set by the test
/// driver (`{"cmd":"stub","name":"pickFolder"}`).
pub struct PickFolderStub(pub Option<PathBuf>);

impl gpui::Global for PickFolderStub {}

/// Shows the folder picker and answers `reply` with the folder.
fn pick_folder(reply: tokio::sync::oneshot::Sender<Option<PathBuf>>, cx: &mut App) {
    if let Some(stub) = cx.try_global::<PickFolderStub>() {
        let _ = reply.send(stub.0.clone());
        return;
    }
    #[cfg(target_os = "macos")]
    {
        let parent = window::main_window(cx)
            .and_then(|h| h.update(cx, |_, window, _| crate::mac::ns_window(window)).ok())
            .flatten();
        // Outside any GPUI update: AppKit runs the sheet's events itself.
        cx.defer(move |_| {
            crate::mac::pick_folder(parent, move |path| {
                let _ = reply.send(path);
            });
        });
    }
    #[cfg(not(target_os = "macos"))]
    {
        let picked = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Add Project".into()),
        });
        cx.foreground_executor()
            .spawn(async move {
                let path = picked
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .flatten()
                    .and_then(|p| p.into_iter().next());
                let _ = reply.send(path);
            })
            .detach();
    }
}
