//! A tray entry exists only for the life of a recording. Activation follows
//! the stop path without mapping a control over the capture.
use crate::app::Message;

use iced::futures::{SinkExt, Stream};

use std::sync::atomic::{AtomicU32, Ordering};
static LEVELS: AtomicU32 = AtomicU32::new(0);
pub fn levels(status: crate::record::Status) {
    let bar = |v: Option<f32>| v.map_or(0, |v| 1 + (v.clamp(0., 1.) * 22.) as u32);
    LEVELS.store(
        if status.paused {
            0
        } else {
            bar(status.loudness) | (bar(status.system_level) << 8)
        },
        Ordering::Relaxed,
    );
}
struct Indicator(tokio::sync::mpsc::Sender<()>, String);

#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl Indicator {
    #[zbus(property)]
    fn id(&self) -> &str {
        "studio-recording"
    }
    #[zbus(property)]
    fn title(&self) -> String {
        self.1.clone()
    }
    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }
    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }
    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
        let mut pixels = Vec::new();
        let levels = LEVELS.load(Ordering::Relaxed);
        for y in -16..16 {
            for x in -16..16 {
                let r = x * x + y * y;
                let bar = if x < 0 { levels & 255 } else { levels >> 8 };
                if bar > 0 && (3..=6).contains(&i32::abs(x)) && (-11..=11).contains(&y) {
                    pixels.extend_from_slice(if y > 11 - bar as i32 {
                        &[255, 120, 255, 170]
                    } else {
                        &[255, 80, 22, 25]
                    });
                    continue;
                }
                pixels.extend_from_slice(if r < 140 {
                    &[255, 234, 52, 66]
                } else if r < 210 {
                    &[255, 255, 255, 255]
                } else {
                    &[0, 0, 0, 0]
                });
            }
        }
        vec![(32, 32, pixels)]
    }
    fn activate(&self, _x: i32, _y: i32) {
        let _ = self.0.try_send(());
    }
}

pub fn watch(title: &str) -> impl Stream<Item = Message> + use<> {
    let title = title.to_owned();
    iced::stream::channel(1, async move |mut out| {
        let (send, mut receive) = tokio::sync::mpsc::channel(1);
        let Ok(bus) = zbus::Connection::session().await else {
            return;
        };
        let path = "/StatusNotifierItem";
        if bus
            .object_server()
            .at(path, Indicator(send, title))
            .await
            .is_err()
        {
            return;
        }
        if bus
            .call_method(
                Some("org.kde.StatusNotifierWatcher"),
                "/StatusNotifierWatcher",
                Some("org.kde.StatusNotifierWatcher"),
                "RegisterStatusNotifierItem",
                &(path,),
            )
            .await
            .is_err()
        {
            return;
        }
        let confirmed = zbus::Proxy::new(
            &bus,
            "org.kde.StatusNotifierWatcher",
            "/StatusNotifierWatcher",
            "org.kde.StatusNotifierWatcher",
        )
        .await;
        if let Ok(watcher) = confirmed
            && watcher
                .get_property::<bool>("IsStatusNotifierHostRegistered")
                .await
                .is_ok_and(|ready| ready)
        {
            let _ = out.send(Message::TrayReady).await;
        }
        let mut last = 0;
        LEVELS.store(0, Ordering::Relaxed);
        loop {
            tokio::select! {
                event=receive.recv()=>if event.is_none(){break},
                _=tokio::time::sleep(std::time::Duration::from_millis(150))=>{
                    let now=LEVELS.load(Ordering::Relaxed);
                    if now!=last{
                        last=now;
                        let _=bus.emit_signal(None::<&str>,path,"org.kde.StatusNotifierItem","NewIcon",&()).await;
                    }
                    continue;
                }
            }
            if out.send(Message::Indicator).await.is_err() {
                break;
            }
        }
    })
}

/// Portal registration belongs to the connection that creates the session.
/// Flatpak already provides a verified ID. A native install uses the registry.
pub fn shortcut(title: &str) -> impl Stream<Item = Message> + use<> {
    let title = title.to_owned();
    use enzui_core::portal::global_shortcuts::{GlobalShortcut, run_shortcuts};
    iced::stream::channel(4, async move |mut out| {
        let Ok(bus) = zbus::Connection::session().await else {
            return;
        };
        if !std::path::Path::new("/.flatpak-info").exists() {
            let options = std::collections::HashMap::<&str, zbus::zvariant::Value<'_>>::new();
            // Older desktops without Registry can still support shortcuts.
            let _ = bus
                .call_method(
                    Some("org.freedesktop.portal.Desktop"),
                    "/org/freedesktop/portal/desktop",
                    Some("org.freedesktop.host.portal.Registry"),
                    "Register",
                    &(crate::app::APP_ID, options),
                )
                .await;
        }
        let stop = GlobalShortcut::new(crate::app::STOP, title).preferred_trigger("LOGO+SHIFT+r");
        let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
        let shortcuts = tokio::spawn(run_shortcuts(
            bus,
            vec![
                stop,
                GlobalShortcut::new("pause-studio", crate::i18n::tr("pause"))
                    .preferred_trigger("LOGO+SHIFT+p"),
            ],
            send,
        ));
        while let Some(event) = receive.recv().await {
            if out.send(Message::Shortcut(event)).await.is_err() {
                break;
            }
        }
        shortcuts.abort();
    })
}
