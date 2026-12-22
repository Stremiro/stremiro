use tauri::{
    plugin::{Builder, TauriPlugin},
    Manager, RunEvent, Runtime, WindowEvent,
};

pub use models::*;

// Desktop-only build: the app targets Windows, so the upstream Android/iOS
// plugin module and `cfg(mobile)` wiring are removed.
mod desktop;
mod wrapper;

mod error;
mod models;
mod utils;

pub use error::{Error, Result};

pub use desktop::validate_mpv_config;
use desktop::Mpv;

pub trait MpvExt<R: Runtime> {
    fn mpv(&self) -> &Mpv<R>;
}

impl<R: Runtime, T: Manager<R>> crate::MpvExt<R> for T {
    fn mpv(&self) -> &Mpv<R> {
        self.state::<Mpv<R>>().inner()
    }
}

pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("libmpv")
        .setup(|app, _| {
            unsafe {
                libc::setlocale(libc::LC_NUMERIC, c"C".as_ptr());
            }

            app.manage(Mpv::new(app));
            Ok(())
        })
        .on_event(|app_handle, run_event| {
            if let RunEvent::WindowEvent {
                label,
                event: WindowEvent::Destroyed,
                ..
            } = run_event
            {
                // CloseRequested may still be vetoed by the app's save barrier.
                // Normal close destroys mpv first; this handles forced window
                // destruction. The bounded wait keeps a wedged native call from
                // freezing the event loop — process teardown reclaims the handle.
                if let Err(error) = app_handle
                    .mpv()
                    .destroy_bounded(label, std::time::Duration::from_secs(3))
                {
                    log::error!("Failed to destroy mpv for '{}': {}", label, error);
                }
            } else if matches!(run_event, RunEvent::Exit) {
                let mpv = app_handle.mpv();
                let started = std::time::Instant::now();
                let budget = std::time::Duration::from_secs(2);
                let Some(labels) = mpv
                    .lock_instances_bounded(budget)
                    .map(|instances| instances.keys().cloned().collect::<Vec<_>>())
                else {
                    return;
                };
                for label in labels {
                    if let Err(error) =
                        mpv.destroy_bounded(&label, budget.saturating_sub(started.elapsed()))
                    {
                        log::error!("Failed to destroy mpv on exit for '{}': {}", label, error);
                    }
                }
            }
        })
        .build()
}
