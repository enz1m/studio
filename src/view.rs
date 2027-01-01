//! What the window shows.

use crate::app::{Capture, EXPORT, EditChange, Export, Message, RECORD, Set, Studio, Tab};
use crate::captions::Silence;
use crate::editor::{Editor, Side};
use crate::export::Format;
use crate::i18n::{tr, tr_with};
use crate::library::Entry;
use crate::looks;
use crate::preview::{self, Area, Handles, Pick, Press, Preview, Probe};
use crate::privacy;
use crate::project::{
    BACKGROUNDS, Background, CameraLayout, ClickEffect, Corner, Edit, Focus, Frame, Look, Motion,
    Music, Pace, Place, Point, Shape, Sign, SourceKind, Text, Tune, Zoom,
};
use crate::record::Choice;
use crate::still::Hurry;
use crate::timeline::{self, Below, Change, Item, Part, SHORTEST, Timeline, span};
use enzui_core::semantics::{Live, Role, Semantics};
use enzui_widgets::app_shell::{ShellLayout, enz_app_shell_sized};
use enzui_widgets::button::{ButtonIconPosition, ButtonKind, ButtonSize, EnzButton, enz_button};
use enzui_widgets::combo_box::enz_combo_box;
use enzui_widgets::context_menu_host::enz_context_menu_host;
use enzui_widgets::file_drop::enz_file_drop_target;
use enzui_widgets::icon::enz_icon;
use enzui_widgets::popover::enz_popover;
use enzui_widgets::preferences_row::enz_preferences_row;
use enzui_widgets::pressable::{PressableStyle, enz_pressable};
use enzui_widgets::progress_bar::enz_progress_bar;
use enzui_widgets::scroll_view::enz_scroll_view;
use enzui_widgets::search_field::enz_titlebar_search;
use enzui_widgets::semantics_container::SemanticsContainer;
use enzui_widgets::slider::enz_slider;
use enzui_widgets::status_page::enz_status_page;
use enzui_widgets::stepper::{StepperSize, enz_stepper};
use enzui_widgets::text::{TextSize, TextTone, enz_text};
use enzui_widgets::text_field::enz_text_field;
use enzui_widgets::theme_lookup::palette;
use enzui_widgets::title_bar::{EnzTitleBar, enz_title_bar};
use enzui_widgets::toast::enz_toast;
use enzui_widgets::toast_host::{ToastOverlayPlacement, enz_toast_layer};
use enzui_widgets::toggle::enz_toggle;
use enzui_widgets::view_switcher::{SwitcherPage, enz_view_switcher};
use iced::advanced::widget::Id;
use iced::widget::{
    Space, canvas, column, container, image, mouse_area, responsive, row, shader, stack,
};
use iced::{Alignment, Color, ContentFit, Element, Fill, Length, Radians, Size, gradient, window};
use std::ops::RangeInclusive;
use std::path::Path;
use std::sync::{Arc, LazyLock};
use std::time::Instant;

type View<'a> = Element<'a, Message>;

const BESIDE: f32 = 860.;
const SETTINGS: f32 = 320.;

pub fn root(studio: &Studio, id: window::Id) -> View<'_> {
    if studio.is_control(id) {
        return control(studio);
    }
    enz_app_shell_sized(move |width| match &studio.editor {
        Some(editor) => enz_toast_layer(
            container(
                column![
                    studio.leave_unsaved.as_ref().map(|_| row![
                        enz_text(tr("save-leave")).into_element(),
                        enz_button(tr("save-stay"), Message::KeepEditing).into_element(),
                        enz_button(tr("save-discard"), Message::LeaveUnsaved).into_element()
                    ]
                    .spacing(10)),
                    editor.save_status().1.map(|error| enz_text(tr_with(
                        "save-failed",
                        &[("error", &error)]
                    ))
                    .into_element()),
                    edit(studio, editor, width)
                ]
                .spacing(4),
            )
            .padding(iced::Padding::new(16.).top(4))
            .width(Fill)
            .height(Fill),
            studio
                .notice
                .as_ref()
                .map(|notice| enz_toast(notice, Message::Forget).into_element())
                .or_else(|| {
                    (!studio.look_toast.is_empty())
                        .then(|| studio.look_toast.view().map(Message::LookToast))
                }),
            ToastOverlayPlacement::default(),
        ),
        None => enz_file_drop_target(
            enz_toast_layer(
                library(studio, width),
                studio.aside.as_ref().map(|_| {
                    enz_toast(tr("removed"), Message::Forget)
                        .action(tr("undo"), Message::PutBack)
                        .into_element()
                }),
                ToastOverlayPlacement::default(),
            ),
            Message::DropVideos,
        )
        .into(),
    })
    .layout(ShellLayout::TitlebarContent)
    .titlebar(move || titlebar(studio))
    .on_close(Message::Close)
    .on_window_gesture(Message::Window)
    .into_element()
}

fn control(studio: &Studio) -> View<'_> {
    let button = |icon, label, message, kind| {
        enz_button(tr(label), message)
            .kind(kind)
            .icon(icon)
            .icon_position(ButtonIconPosition::Only)
            .aria_label(tr(label))
            .into_element()
    };
    let status = studio.status;
    let text = match &studio.capture {
        Some(Capture::Running(_)) => {
            let seconds = status.length as u64;
            if status.camera_lost {
                tr("camera-offline")
            } else {
                format!("{}:{:02}", seconds / 60, seconds % 60)
            }
        }
        Some(Capture::Counting(until, _)) => {
            let left = until.saturating_duration_since(Instant::now());
            let seconds = left.as_secs_f32().ceil().max(1.).to_string();
            tr_with("control-counting", &[("seconds", &seconds)])
        }
        Some(Capture::Saving) => tr("control-saving"),
        _ => tr("control-preparing"),
    };
    let running = matches!(studio.capture, Some(Capture::Running(_)));
    let paused = status.paused;
    let dot = container(Space::new().width(10).height(10)).style(move |theme| {
        let p = palette(theme);
        let color = if running && !paused {
            p.danger
        } else {
            p.text_muted
        };
        container::Style {
            background: Some(color.into()),
            border: iced::Border::default().rounded(5),
            ..Default::default()
        }
    });
    let mirror = studio.mirror.clone().filter(|_| running).map(|mirror| {
        image(mirror)
            .width(44)
            .height(44)
            .border_radius(22)
            .opacity(if paused { 0.4_f32 } else { 1. })
    });
    let mut strip = row![]
        .push(mirror)
        .push(dot)
        .push(enz_text(text).into_element())
        .spacing(10)
        .align_y(Alignment::Center);
    if let Some(loudness) = status.loudness.filter(|_| running) {
        strip = strip.push(meter(if paused { 0. } else { loudness }));
    }
    strip = strip.push(Space::new().width(Fill));
    if matches!(studio.capture, Some(Capture::Counting(..))) {
        strip = strip.push(
            enz_button(tr("export-cancel"), Message::CallOff)
                .size(ButtonSize::Sm)
                .into_element(),
        );
    }
    if running {
        let pause = if paused {
            ("play", "resume")
        } else {
            ("pause", "pause")
        };
        strip = strip
            .push(button(
                "trash-2",
                "discard",
                Message::Discard,
                ButtonKind::Quiet,
            ))
            .push(button(
                pause.0,
                pause.1,
                Message::Pause,
                ButtonKind::Secondary,
            ))
            .push(match &studio.stop_keys {
                Some(keys) => enz_button(tr("stop"), Message::Stop)
                    .kind(ButtonKind::Accent)
                    .icon("square")
                    .icon_position(ButtonIconPosition::Only)
                    .aria_label(tr("stop"))
                    .tooltip(format!("{} ({keys})", tr("stop")))
                    .into_element(),
                None => button("square", "stop", Message::Stop, ButtonKind::Accent),
            });
    }
    mouse_area(
        container(
            column![strip]
                .push(studio.warn_about_focus.then(|| {
                    enz_text(tr("focus-warning"))
                        .size(TextSize::Footnote)
                        .into_element()
                }))
                .align_x(Alignment::Center),
        )
        .padding([0, 10])
        .center_y(Fill)
        .width(Fill)
        .style(|theme| container::Style {
            background: Some(palette(theme).surface.into()),
            ..Default::default()
        }),
    )
    .on_press(Message::Drag)
    .into()
}

fn meter<'a>(loudness: f32) -> View<'a> {
    let bar = move |width: f32, strong: bool| {
        container(Space::new().width(width).height(4)).style(move |theme| {
            let p = palette(theme);
            container::Style {
                background: Some(if strong { p.success } else { p.surface_alt }.into()),
                border: iced::Border::default().rounded(2),
                ..Default::default()
            }
        })
    };
    stack![bar(40., false), bar(40. * loudness, true)].into()
}

fn titlebar(studio: &Studio) -> View<'_> {
    let bar = enz_title_bar().title(studio.title()).id("studio-titlebar");
    let Some(editor) = &studio.editor else {
        return library_titlebar(studio, bar);
    };
    let step = |icon, label, message, enabled| {
        enz_button(tr(label), message)
            .kind(ButtonKind::Quiet)
            .icon(icon)
            .icon_position(ButtonIconPosition::Only)
            .aria_label(tr(label))
            .enabled(enabled)
            .into_element()
    };
    let open = enz_button(tr("export"), Message::Exporting(!studio.export_open))
        .id(Id::new(EXPORT[0]))
        .kind(ButtonKind::Accent)
        .size(ButtonSize::Sm)
        .into_element();
    let export = enz_popover(
        open,
        studio.export_open.then(|| export(studio, editor)),
        || Message::Exporting(false),
    )
    .alignment(enzui_core::placement::Alignment::End)
    .width(300.)
    .scope(Id::new(EXPORT[1]))
    .label(tr("export"))
    .into_element();
    bar.leading(
        enz_button(tr("back"), Message::Back)
            .kind(ButtonKind::Quiet)
            .icon("arrow-left")
            .icon_position(ButtonIconPosition::Only)
            .aria_label(tr("back"))
            .into_element(),
    )
    .push(Space::new().width(Fill))
    .push(
        row![].push(
            editor
                .narration
                .is_some()
                .then(|| button("voice-finish", Message::Narrate, ButtonKind::Accent)),
        ),
    )
    .push(
        row![].push(
            matches!(
                editor.project.recording.source,
                SourceKind::Screen | SourceKind::Window
            )
            .then(|| {
                enz_button(tr("retake"), Message::Retake)
                    .icon("rotate-ccw")
                    .size(ButtonSize::Sm)
                    .tooltip(tr("retake-key"))
                    .into_element()
            }),
        ),
    )
    .push(step("undo-2", "undo", Message::Undo, editor.can_undo()))
    .push(step("redo-2", "redo", Message::Redo, editor.can_redo()))
    .push(export)
    .into_element()
}

fn library_titlebar<'a>(studio: &'a Studio, bar: EnzTitleBar<'a, Message>) -> View<'a> {
    let bar = bar.push(Space::new().width(Fill));
    // The empty library has the same buttons in its middle.
    if studio.library.as_ref().is_none_or(Vec::is_empty) {
        return bar.into_element();
    }
    let open_video = enz_button(tr("open-video"), Message::ChooseVideo)
        .kind(ButtonKind::Quiet)
        .size(ButtonSize::Sm)
        .icon("folder-open")
        .aria_label(tr("open-video"))
        .enabled(!studio.asking);
    let screenshot = enz_button(tr("screenshot"), Message::Screenshot)
        .kind(ButtonKind::Quiet)
        .size(ButtonSize::Sm)
        .icon("camera")
        .aria_label(tr("screenshot"))
        .enabled(!studio.asking);
    bar.push(
        enz_titlebar_search(&studio.search, Message::Search)
            .placeholder(tr("search"))
            .on_clear(Message::Search(String::new()))
            .id("studio-search")
            .into_element(),
    )
    .push(if studio.width < 640. {
        open_video
            .icon_position(ButtonIconPosition::Only)
            .tooltip(tr("open-video"))
            .into_element()
    } else {
        open_video.into_element()
    })
    .push(if studio.width < 520. {
        screenshot
            .icon_position(ButtonIconPosition::Only)
            .tooltip(tr("screenshot"))
            .into_element()
    } else {
        screenshot.into_element()
    })
    .push(record_button(studio, ButtonSize::Sm))
    .into_element()
}

fn lens(studio: &Studio) -> Option<View<'_>> {
    let lenses = &studio.lenses;
    if !studio.choice.camera || lenses.len() < 2 {
        return None;
    }
    let chosen = studio.choice.lens.as_ref();
    let chosen = lenses.iter().find(|lens| Some(&lens.node) == chosen);
    let labels = lenses.iter().map(|lens| lens.label.clone()).collect();
    let message = |n: usize| {
        Message::Choice(Choice {
            lens: lenses.get(n).map(|lens| lens.node.clone()),
            ..studio.choice.clone()
        })
    };
    let first = message(0);
    Some(
        enz_combo_box(
            "",
            labels,
            chosen.or(lenses.first()).map(|lens| lens.label.clone()),
            move |_| first.clone(),
        )
        .on_select_index(message)
        .aria_label(tr("record-camera"))
        .width(Fill)
        .into(),
    )
}

// Says what is recorded besides the screen before the desktop asks the rest.
fn record_button(studio: &Studio, size: ButtonSize) -> View<'_> {
    let open = enz_button(tr("record"), Message::Recording(!studio.record_open))
        .id(Id::new(RECORD[0]))
        .kind(ButtonKind::Accent)
        .size(size)
        .icon("video")
        .enabled(!studio.asking)
        .into_element();
    let switch = |label, on, change: fn(&mut Choice, bool)| {
        let choice = studio.choice.clone();
        enz_preferences_row(tr(label))
            .switch(on, move |on| {
                let mut choice = choice.clone();
                change(&mut choice, on);
                Message::Choice(choice)
            })
            .into_element()
    };
    let choice = &studio.choice;
    let page = column![
        switch("record-microphone", choice.microphone, |choice, on| {
            choice.microphone = on;
        }),
        switch("record-sound", choice.sound, |choice, on| choice.sound = on),
        switch("record-camera", choice.camera, |choice, on| {
            choice.camera = on;
        }),
    ]
    .push(lens(studio))
    .push(switch(
        "record-countdown",
        choice.countdown,
        |choice, on| {
            choice.countdown = on;
        },
    ))
    .push(
        enz_text(match &studio.stop_keys {
            Some(keys) => tr_with("record-reopen-shortcut", &[("keys", keys)]),
            None => tr("record-reopen"),
        })
        .into_element(),
    )
    .push(
        enz_button(tr("record-choose"), Message::Record)
            .kind(ButtonKind::Accent)
            .fill_width(true)
            .into_element(),
    )
    .spacing(12)
    .width(Fill);
    enz_popover(open, studio.record_open.then(|| page.into()), || {
        Message::Recording(false)
    })
    .alignment(if size == ButtonSize::Lg {
        enzui_core::placement::Alignment::Start
    } else {
        enzui_core::placement::Alignment::End
    })
    .width(300.)
    .scope(Id::new(RECORD[1]))
    .label(tr("record"))
    .into_element()
}

fn library(studio: &Studio, width: f32) -> View<'_> {
    let Some(entries) = &studio.library else {
        return Space::new().into();
    };
    let notice: Option<View<'_>> = if let Some(Export::Running(part)) = studio.export.as_ref() {
        Some(
            column![
                exporting(studio, *part),
                enz_button(tr("export-cancel"), Message::CancelExport).into_element()
            ]
            .spacing(6)
            .into(),
        )
    } else if studio.retry.is_some() {
        Some(
            row![
                enz_text(tr("export-interrupted")).into_element(),
                enz_button(tr("export-retry"), Message::RetryExport).into_element()
            ]
            .spacing(12)
            .align_y(Alignment::Center)
            .into(),
        )
    } else {
        studio.notice.as_ref().map(|notice| {
            let denied = *notice == tr("record-background");
            let settings = denied.then(|| {
                enz_button(tr("open-settings"), Message::OpenSettings)
                    .kind(ButtonKind::Secondary)
                    .into_element()
            });
            row![enz_text(notice.clone()).into_element()]
                .push(settings)
                .spacing(12)
                .align_y(Alignment::Center)
                .into()
        })
    };
    if entries.is_empty() {
        let buttons = row![
            record_button(studio, ButtonSize::Lg),
            enz_button(tr("screenshot"), Message::Screenshot)
                .kind(ButtonKind::Secondary)
                .size(ButtonSize::Lg)
                .icon("camera")
                .enabled(!studio.asking)
                .into_element(),
            enz_button(tr("open-video"), Message::ChooseVideo)
                .kind(ButtonKind::Secondary)
                .size(ButtonSize::Lg)
                .icon("folder-open")
                .enabled(!studio.asking)
                .into_element(),
        ]
        .spacing(10);
        return container(
            column![
                container(
                    enz_status_page(tr("empty-title"))
                        .description(tr("empty-text"))
                        .icon("video")
                        .compact(true)
                        .into_element()
                )
                .height(Length::Shrink),
                buttons,
            ]
            .push(notice)
            .spacing(20)
            .align_x(Alignment::Center),
        )
        .center(Fill)
        .into();
    }
    let wanted = studio.search.trim().to_lowercase();
    let found: Vec<&Entry> = entries
        .iter()
        .filter(|entry| entry.name.to_lowercase().contains(&wanted))
        .collect();
    if found.is_empty() {
        return enz_status_page(tr("search-empty"))
            .icon("search")
            .into_element();
    }
    let room = width - 2. * MARGIN;
    let columns = ((room + BETWEEN) / 290.).floor().max(1.);
    let across = (room + BETWEEN) / columns - BETWEEN;
    let mut page = column![]
        .push(notice)
        .spacing(BETWEEN)
        .padding([12., MARGIN]);
    for line in found.chunks(columns as usize) {
        let mut cards = row![].spacing(BETWEEN);
        for entry in line {
            let menu = if studio.menu.0 == entry.folder {
                &studio.menu.1
            } else {
                &studio.closed
            };
            cards = cards.push(
                enz_context_menu_host(card(entry, across), &menu.0, &menu.1, |event| {
                    Message::Menu(entry.folder.clone(), event)
                })
                .label(entry.name.clone())
                .into_element(),
            );
        }
        page = page.push(cards);
    }
    enz_scroll_view(page).into_element()
}

const MARGIN: f32 = 20.;
const BETWEEN: f32 = 12.;

fn card(entry: &Entry, across: f32) -> View<'_> {
    const PADDING: f32 = 8.;
    const HEIGHT: f32 = 160.;
    let ratio = entry.ratio as f32;
    let width = (HEIGHT * ratio).min(across - 2. * PADDING);
    let poster: View<'_> = match &entry.poster {
        Some(poster) => image(poster)
            .width(width)
            .height(width / ratio)
            .content_fit(ContentFit::Cover)
            .border_radius(8)
            .into(),
        None if entry.unavailable.is_some() => {
            enz_text(entry.unavailable.clone().unwrap_or_default())
                .size(TextSize::Footnote)
                .into_element()
        }
        None => enz_text(tr(if entry.private {
            "privacy-hidden"
        } else {
            "poster-making"
        }))
        .size(TextSize::Footnote)
        .into_element(),
    };
    let made = jiff::Timestamp::from_second(entry.recording.created)
        .map(|at| {
            at.to_zoned(jiff::tz::TimeZone::system())
                .strftime("%-d %B %Y")
                .to_string()
        })
        .unwrap_or_default();
    let details = if entry.recording.source == SourceKind::Picture {
        made
    } else {
        format!("{made} · {}", clock(entry.length))
    };
    enz_pressable(
        column![
            container(poster).center_x(Fill).center_y(HEIGHT),
            enz_text(entry.name.clone()).into_element(),
            enz_text(details)
                .size(TextSize::Footnote)
                .tone(TextTone::Muted)
                .into_element(),
        ]
        .spacing(4)
        .width(Fill)
        .into(),
        Message::Open(entry.folder.clone()),
    )
    .style(PressableStyle::Plain)
    .radius(12.)
    .aria_label(entry.name.clone())
    .padding(PADDING)
    .width(across)
    .into_element()
}

fn edit<'a>(studio: &'a Studio, editor: &'a Editor, width: f32) -> View<'a> {
    const GAP: f32 = 8.;
    const TRANSPORT: f32 = 36.;
    let still = editor.project.recording.source == SourceKind::Picture;
    responsive(move |room: Size| -> View<'_> {
        let beside = width >= BESIDE || (width >= 560. && room.width > 1.3 * room.height);
        let aside = if width >= BESIDE { SETTINGS } else { 250. };
        let settings = settings(studio, editor);
        if still {
            let picture: View<'_> = container(picture(editor)).center(Fill).into();
            return if beside {
                row![picture, container(settings).width(aside)]
                    .spacing(16)
                    .into()
            } else {
                column![picture, container(settings).height(Length::Fill.max(260.))]
                    .spacing(GAP)
                    .into()
            };
        }
        let [wide, high] = editor.plan.size(1080).map(|v| v as f32);
        let left = room.height - TRANSPORT - 2. * GAP;
        let (across, left) = if beside {
            (room.width - aside - 16., left)
        } else {
            (room.width, (left - GAP) * 0.65)
        };
        let heard = editor.waves.iter().any(|wave| !wave.is_empty());
        // What the picture does not need makes the timeline easier to use.
        let [low, most] = timeline::heights(heard, &editor.project.edit);
        let timeline = (left - across * high / wide).clamp(low, most);
        let strip = Timeline {
            removal: editor
                .hovered
                .or(editor.focused)
                .or_else(|| {
                    editor.preview_end.map(|end| {
                        editor
                            .suggestion(true)
                            .is_some_and(|s| editor.project.edit.video_time(s) == end)
                    })
                })
                .and_then(|first| {
                    editor
                        .suggestion(first)
                        .map(|t| (first, editor.project.edit.video_time(t)))
                }),
            project: &editor.project,
            pictures: if editor.project.edit.private() {
                &[]
            } else {
                &editor.strip
            },
            waves: [&editor.waves[0], &editor.waves[1]],
            clicks: editor.plan.clicks(),
            at: editor.at,
            selected: editor.selected,
            window: editor.window(),
        };
        let told = Semantics::new(Role::Status)
            .label(told(editor))
            .live(Some(Live::Polite));
        let main = column![
            container(picture(editor)).center(Fill),
            transport(editor, width),
            SemanticsContainer::leaf(
                Element::from(stack![
                    canvas(Below(strip)).width(Fill).height(timeline),
                    canvas(strip).width(Fill).height(timeline),
                ])
                .map(Message::Timeline),
                told
            ),
        ]
        .spacing(GAP)
        .width(Fill)
        .height(Fill);
        if beside {
            row![main, container(settings).width(aside).height(room.height)]
                .height(room.height)
                .spacing(16)
                .into()
        } else {
            column![
                container(main).height(Length::FillPortion(2)),
                container(settings).height(Length::FillPortion(1)),
            ]
            .spacing(GAP)
            .into()
        }
    })
    .into()
}

fn picture(editor: &Editor) -> View<'_> {
    let Some(picture) = editor.picture.clone() else {
        return Space::new().into();
    };
    let plan = editor.seen();
    let [width, height] = plan.size(1080).map(|v| v as f32);
    let framed = editor.framed();
    let pick = match (framed, editor.text()) {
        _ if editor.picking => Pick::Word,
        (Some(zoom), _) => Pick::Area(zoom),
        (_, Some((_, text))) => Pick::Text(text.place),
        _ => match editor.sign() {
            Some((_, sign)) => Pick::Sign(sign),
            None => Pick::Play,
        },
    };
    responsive(move |room| {
        let fit = (room.width / width).min(room.height / height);
        let [width, height] = [width, height].map(|side| (side * fit).floor());
        let shown: Element<'_, Press> = shader(Preview {
            plan: plan.clone(),
            picture: picture.clone(),
            at: editor.at,
            step: if editor.playing.is_some() {
                1. / 60.
            } else {
                0.
            },
            pick,
            editing: editor.editing(),
        })
        .width(width)
        .height(height)
        .into();
        let painted: Element<'_, Press> = match &editor.painted {
            Some(painted) => image(painted.clone()).width(width).height(height).into(),
            None => Space::new().into(),
        };
        let probe = (!editor.paints()).then_some(Probe);
        let handles = editor.sign().map(|(_, sign)| {
            canvas(Handles {
                plan: editor.plan.clone(),
                at: editor.at,
                sign,
            })
            .width(width)
            .height(height)
        });
        let area = framed.map(|zoom| {
            canvas(Area {
                plan: plan.clone(),
                at: editor.at,
                zoom,
            })
            .width(width)
            .height(height)
        });
        let shown: Element<'_, Press> = stack![painted, shown]
            .push(
                editor
                    .privacy_found
                    .as_ref()
                    .and_then(|r| r.as_ref().ok())
                    .map(|scan| {
                        canvas(preview::Suggestions {
                            plan,
                            scan,
                            at: editor.at,
                        })
                        .width(width)
                        .height(height)
                    }),
            )
            .push(handles)
            .push(area)
            .push(probe)
            .width(width)
            .height(height)
            .into();
        let mut layer = stack![shown.map(Message::Pressed)]
            .width(width)
            .height(height);
        if let Some((i, text)) = editor.text().filter(|_| editor.editing().is_some()) {
            let wide = width.min(300.);
            let left = (width * text.place[0] - wide / 2.).clamp(0., width - wide);
            let top = (height * text.place[1] - 20.).clamp(0., (height - 44.).max(0.));
            let field = enz_text_field("", tr("type-here"), &text.text, move |words| {
                Message::Set(Set(
                    Some("words"),
                    Arc::new(move |edit: &mut Edit| {
                        if let Some(text) = edit.texts.get_mut(i) {
                            text.text.clone_from(&words);
                        }
                    }),
                ))
            })
            .on_blur(Message::Settle)
            .id(Id::new("text-words"))
            .aria_label(tr("text-words"))
            .into_element();
            layer = layer.push(column![
                Space::new().height(top),
                row![Space::new().width(left), container(field).width(wide)]
            ]);
        }
        container(layer).center(Fill)
    })
    .width(Fill)
    .into()
}

fn tool<'a>(
    icon: &str,
    label: &'static str,
    key: &str,
    message: Message,
    compact: bool,
) -> View<'a> {
    let button =
        tool_button(icon, label, message, compact).tooltip(format!("{} ({key})", tr(label)));
    button.into_element()
}

fn add_zoom<'a>(editor: &Editor, compact: bool) -> View<'a> {
    if !editor.zoomed() {
        return tool("zoom-in", "add-zoom", "Z", Message::AddZoom, compact);
    }
    tool_button("zoom-in", "add-zoom", Message::AddZoom, compact)
        .enabled(false)
        .tooltip(tr("add-zoom-taken"))
        .into_element()
}

fn tool_button<'a>(
    icon: &str,
    label: &'static str,
    message: Message,
    compact: bool,
) -> EnzButton<'a, Message> {
    let button = enz_button(tr(label), message)
        .kind(ButtonKind::Quiet)
        .size(ButtonSize::Sm)
        .icon(icon)
        .aria_label(tr(label));
    if compact {
        button.icon_position(ButtonIconPosition::Only)
    } else {
        button
    }
}

fn magnifier(editor: &Editor) -> View<'static> {
    let [nearer, farther] = editor.magnifies();
    if editor.length() < 30. {
        return Space::new().into();
    }
    let button = |icon, label, key: &str, can, by| {
        enz_button(tr(label), Message::Timeline(Change::Magnify(by, editor.at)))
            .kind(ButtonKind::Quiet)
            .size(ButtonSize::Sm)
            .icon(icon)
            .icon_position(ButtonIconPosition::Only)
            .enabled(can)
            .aria_label(tr(label))
            .tooltip(format!("{} ({key})", tr(label)))
            .into_element()
    };
    row![
        button("minus", "timeline-farther", "−", farther, 0.5),
        button("plus", "timeline-nearer", "+", nearer, 2.),
    ]
    .into()
}

fn transport(editor: &Editor, width: f32) -> View<'_> {
    let playing = editor.playing.is_some();
    let compact = width < 1120.;
    let side = |content: View<'static>, align| container(content).width(Fill).align_x(align);
    let play = enz_button(tr(if playing { "pause" } else { "play" }), Message::Play)
        .kind(ButtonKind::Secondary)
        .icon(if playing { "pause" } else { "play" })
        .icon_position(ButtonIconPosition::Only)
        .aria_label(tr(if playing { "pause" } else { "play" }))
        .into_element();
    row![
        side(
            if let Some(percent) = editor.analysis {
                enz_progress_bar(f32::from(percent) / 100.)
                    .label(&format!("{}  {percent}%", tr("analysing")))
                    .into_element()
            } else {
                enz_text(format!("{} / {}", clock(editor.at), clock(editor.length())))
                    .tone(TextTone::Muted)
                    .into_element()
            },
            Alignment::Start
        ),
        play,
        side(
            row![
                magnifier(editor),
                tool("scissors", "split", "S", Message::Split, compact),
            ]
            .push(editor.has_pointer().then(|| {
                tool(
                    "mouse-pointer-click",
                    "mark-click",
                    "C",
                    Message::Mark,
                    compact,
                )
            }))
            .push(add_zoom(editor, compact))
            .push(tool("type", "add-text", "T", Message::AddText, compact))
            .spacing(4)
            .into(),
            Alignment::End
        ),
    ]
    .align_y(Alignment::Center)
    .into()
}

const BODY: iced::Padding = iced::Padding {
    top: 4.,
    right: 12.,
    bottom: 4.,
    left: 2.,
};

fn settings<'a>(studio: &'a Studio, editor: &'a Editor) -> View<'a> {
    if editor.project.recording.source == SourceKind::Picture {
        let body = match editor.sign() {
            Some((i, sign)) => pointed(editor, i, sign),
            None => column![look(studio, editor), signs(studio, editor)]
                .spacing(12)
                .into(),
        };
        return enz_scroll_view(container(body).padding(BODY)).into_element();
    }
    let tabs = editor.tabs();
    let pages: Vec<_> = tabs
        .iter()
        .map(|tab| {
            let (id, title, icon) = match tab {
                Tab::Look => ("look", "tab-look", "palette"),
                Tab::Pointer => ("pointer", "tab-pointer", "mouse-pointer-2"),
                Tab::Motion => ("motion", "tab-motion", "zoom-in"),
                Tab::Text => ("text", "tab-text", "type"),
                Tab::Audio => ("audio", "tab-audio", "volume-2"),
                Tab::Camera => ("camera", "tab-camera", "user-round"),
            };
            SwitcherPage::new(id, tr(title)).with_icon(icon)
        })
        .collect();
    let selected = tabs.iter().position(|tab| *tab == studio.tab).unwrap_or(0);
    let active = tabs.get(selected).copied().unwrap_or_default();
    let body = match active {
        Tab::Look => look(studio, editor),
        Tab::Text => match editor.text() {
            Some((i, text)) => words(editor, i, text),
            None => match editor.sign() {
                Some((i, sign)) => pointed(editor, i, sign),
                None => texts(studio, editor),
            },
        },
        Tab::Audio => audio(editor),
        Tab::Camera => person(editor),
        Tab::Pointer => pointer(&editor.project.edit),
        Tab::Motion => zooming(editor),
    };
    let mut panel = column![].spacing(6);
    if editor.interrupted_voice.is_some() {
        panel = panel.push(heading("voice-pending")).push(
            row![
                button(
                    "voice-keep",
                    Message::RecoverVoice(true),
                    ButtonKind::Secondary
                ),
                button(
                    "voice-discard",
                    Message::RecoverVoice(false),
                    ButtonKind::Secondary
                )
            ]
            .spacing(8),
        );
    }
    for first in [true, false] {
        if let Some(edge) = editor.suggestion(first) {
            let seconds = if first {
                edge
            } else {
                editor.project.recording.duration - edge
            };
            let label = if first { "trim-idle" } else { "trim-stop" };
            let action = enz_button(
                format!("{} · {seconds:.1} s", tr(label)),
                Message::TrimEdge(first),
            )
            .id(Id::new(label))
            .kind(ButtonKind::Secondary)
            .size(ButtonSize::Sm)
            .fill_width(true)
            .into_element();
            let play = enz_button(tr("preview-cut"), Message::PreviewEdge(first))
                .icon("play")
                .icon_position(ButtonIconPosition::Only)
                .aria_label(tr("preview-cut"))
                .size(ButtonSize::Sm)
                .into_element();
            panel = panel.push(
                mouse_area(
                    container(row![container(action).width(Fill), play].spacing(4)).height(34),
                )
                .on_enter(Message::HoverEdge(Some(first)))
                .on_exit(Message::HoverEdge(None)),
            );
        } else if editor.offered(first) {
            panel = panel.push(Space::new().height(34));
        }
    }
    panel
        .push(
            enz_view_switcher(pages, selected, Message::Tab)
                .collapse_inactive_labels(true)
                .into_element(),
        )
        .push(enz_scroll_view(container(body).padding(BODY)).into_element())
        .into()
}

fn set(change: impl Fn(&mut Edit) + Send + Sync + 'static) -> Message {
    Message::Set(Set(None, Arc::new(change)))
}

fn slider<'a>(
    label: &'static str,
    range: RangeInclusive<f32>,
    value: f32,
    format: fn(f32) -> String,
    change: fn(&mut Edit, f32),
) -> View<'a> {
    enz_slider(range, value, move |value| {
        Message::Set(Set(
            Some(label),
            Arc::new(move |edit: &mut Edit| change(edit, value)),
        ))
    })
    .on_release(Message::Settle)
    .label(&tr(label))
    .show_value(true)
    .value_format(format)
    .into_element()
}

fn switch<'a>(label: &'static str, on: bool, change: impl Fn(bool) -> Message + 'a) -> View<'a> {
    row![
        enz_text(tr(label)).size(TextSize::Footnote).into_element(),
        iced::widget::space::horizontal(),
        enz_toggle(on, "", change)
            .aria_label(tr(label))
            .into_element(),
    ]
    .align_y(iced::Center)
    .into()
}

fn percent(value: f32) -> String {
    format!("{:.0} %", value * 100.)
}

/// An enlargement or a speed, the same everywhere.
pub fn times(value: f32) -> String {
    let digits = format!("{value:.2}");
    let digits = digits.trim_end_matches('0').trim_end_matches('.');
    format!("{digits}×")
}

fn heading<'a>(label: &'static str) -> View<'a> {
    enz_text(tr(label))
        .size(TextSize::Footnote)
        .tone(TextTone::Muted)
        .into_element()
}

fn look<'a>(studio: &'a Studio, editor: &'a Editor) -> View<'a> {
    const SHAPES: [(Shape, &str); 4] = [
        (Shape::Wide, "shape-wide"),
        (Shape::Tall, "shape-tall"),
        (Shape::Square, "shape-square"),
        (Shape::Original, "shape-original"),
    ];
    let style = &editor.project.edit.style;
    const FRAMES: [(Frame, &str); 2] =
        [(Frame::None, "frame-none"), (Frame::Device, "frame-device")];
    let shapes = SHAPES.map(|(_, name)| SwitcherPage::new(name, tr(name)));
    let shape = SHAPES.iter().position(|(s, ..)| *s == style.shape);
    let still = editor.project.recording.source == SourceKind::Picture;
    let mut swatches = column![].spacing(8);
    let choices: Vec<Background> = BACKGROUNDS.into_iter().chain([Background::None]).collect();
    for (line, part) in choices.chunks(5).enumerate() {
        let mut cells = row![].spacing(8);
        for (n, choice) in part.iter().enumerate() {
            cells = cells.push(swatch(
                line * 5 + n + 1,
                choice,
                style.background == *choice,
                still,
            ));
        }
        if part.len() < 5 {
            cells = cells.push(own_picture(editor));
        }
        swatches = swatches.push(cells);
    }
    let mut page = column![
        heading("shape"),
        enz_view_switcher(shapes.to_vec(), shape.unwrap_or(0), |i| {
            let shape = SHAPES.get(i).map_or(Shape::Wide, |(shape, ..)| *shape);
            set(move |edit| edit.style.shape = shape)
        })
        .stretch(true)
        .aria_label(tr("shape"))
        .into_element(),
        heading("background"),
        swatches,
    ]
    .spacing(12);
    let frames = FRAMES.map(|(_, name)| SwitcherPage::new(name, tr(name)));
    let frame = FRAMES.iter().position(|(f, ..)| *f == style.frame);
    if let Background::Picture { blur, .. } = style.background {
        page = page.push(slider("blur", 0.0..=1., blur, percent, |edit, value| {
            if let Background::Picture { blur, .. } = &mut edit.style.background {
                *blur = value;
            }
        }));
    }
    if style.background != Background::None {
        page = page.push(slider(
            "padding",
            0.0..=0.3,
            style.padding,
            percent,
            |e, v| {
                e.style.padding = v;
            },
        ));
    }
    // Only where the whole recording would leave much of the video empty.
    if editor.plan.stage().tight {
        page = page.push(switch("fill", style.fill, |on| {
            set(move |edit| edit.style.fill = on)
        }));
    }
    page = page.push(heading("frame")).push(
        enz_view_switcher(frames.to_vec(), frame.unwrap_or(0), |i| {
            let frame = FRAMES.get(i).map_or(Frame::None, |(frame, ..)| *frame);
            set(move |edit| edit.style.frame = frame)
        })
        .stretch(true)
        .aria_label(tr("frame")),
    );
    page = page.push(slider(
        "rounding",
        0.0..=60.,
        style.rounding,
        |v| format!("{v:.0}"),
        |e, v| e.style.rounding = v,
    ));
    if style.background != Background::None {
        page = page.push(slider("shadow", 0.0..=1., style.shadow, percent, |e, v| {
            e.style.shadow = v;
        }));
    }
    page = page.push(heading("looks"));
    for (path, kept) in &studio.looks {
        if let Some((Some(named), name)) = &studio.naming
            && named == path
        {
            page = page.push(name_row(name));
            continue;
        }
        page = page.push(
            row![
                enz_button(kept.name.clone(), Message::UseLook(path.clone()))
                    .kind(ButtonKind::Secondary)
                    .fill_width(true)
                    .into_element(),
                enz_button(
                    tr("look-rename-label"),
                    Message::NameLook(Some(path.clone()))
                )
                .kind(ButtonKind::Quiet)
                .icon("pencil")
                .icon_position(ButtonIconPosition::Only)
                .aria_label(tr("look-rename-label"))
                .into_element(),
                enz_button(tr("look-remove"), Message::RemoveLook(path.clone()))
                    .kind(ButtonKind::Quiet)
                    .icon("trash-2")
                    .icon_position(ButtonIconPosition::Only)
                    .aria_label(tr("look-remove"))
                    .into_element(),
            ]
            .spacing(6),
        );
    }
    if let Some((None, name)) = &studio.naming {
        return page.push(name_row(name)).into();
    }
    page.push(
        enz_button(tr("look-keep"), Message::NameLook(None))
            .kind(ButtonKind::Quiet)
            .icon("plus")
            .fill_width(true)
            .into_element(),
    )
    .into()
}

fn name_row(name: &str) -> View<'_> {
    column![
        enz_text_field("", tr("look-name-label"), name, Message::LookName)
            .on_submit(Message::KeepLook)
            .into_element(),
        row![
            enz_button(tr("look-cancel-label"), Message::CancelLook)
                .kind(ButtonKind::Secondary)
                .fill_width(true)
                .into_element(),
            enz_button(tr("look-save-label"), Message::KeepLook)
                .enabled(!name.trim().is_empty())
                .kind(ButtonKind::Accent)
                .fill_width(true)
                .into_element(),
        ]
        .spacing(6),
    ]
    .spacing(6)
    .into()
}

fn music(edit: &Edit) -> View<'_> {
    const TUNES: [(Option<Tune>, &str); 4] = [
        (None, "music-none"),
        (Some(Tune::Calm), "music-calm"),
        (Some(Tune::Bright), "music-bright"),
        (Some(Tune::Steady), "music-steady"),
    ];
    let mut pages = TUNES.map(|(_, id)| SwitcherPage::new(id, tr(id))).to_vec();
    pages.push(SwitcherPage::new("music-own", tr("music-own")));
    let selected = match &edit.music {
        Some(Music { file: Some(_), .. }) => TUNES.len(),
        music => {
            let tune = music.as_ref().map(|music| music.tune);
            TUNES.iter().position(|(t, _)| *t == tune).unwrap_or(0)
        }
    };
    enz_view_switcher(pages, selected, |i| match TUNES.get(i) {
        Some((tune, _)) => set(move |edit| {
            let volume = edit.music.as_ref().map_or(1., |music| music.volume);
            edit.music = tune.map(|tune| Music {
                tune,
                file: None,
                volume,
            });
        }),
        None => Message::ChooseMusic,
    })
    .stretch(true)
    .aria_label(tr("music"))
    .into_element()
}

fn own_picture(editor: &Editor) -> View<'_> {
    let chosen = match &editor.project.edit.style.background {
        Background::Picture { file, .. } => Some(editor.project.folder.join(file)),
        _ => None,
    };
    let selected = chosen.is_some();
    let inside: View<'_> = match chosen {
        Some(path) => image(path)
            .width(Fill)
            .height(32)
            .content_fit(ContentFit::Cover)
            .border_radius(6)
            .into(),
        None => enz_icon("image-plus").size(16.).into_element(),
    };
    let cell = container(inside)
        .center_x(Fill)
        .align_y(Alignment::Center)
        .height(32)
        .style(move |theme| container::Style {
            background: Some(palette(theme).surface_alt.into()),
            border: iced::Border {
                color: palette(theme).border,
                width: if selected { 0. } else { 1. },
                radius: 6.0.into(),
            },
            ..Default::default()
        });
    enz_pressable(cell.into(), Message::ChoosePicture)
        .selected(selected)
        .selectable(true)
        .aria_label(tr("background-choose"))
        .padding(3)
        .radius(9.)
        .min_height(0.)
        .width(Fill)
        .into_element()
}

fn choice<'a, T: Copy + PartialEq + Send + Sync + 'static>(
    options: &'static [(T, &'static str)],
    now: T,
    change: fn(&mut Edit, usize, T),
    item: usize,
) -> View<'a> {
    let pages = options.iter().map(|(_, id)| SwitcherPage::new(*id, tr(id)));
    let selected = options.iter().position(|(value, _)| *value == now);
    enz_view_switcher(pages.collect(), selected.unwrap_or(0), move |i| {
        let value = options.get(i).map_or(now, |(value, _)| *value);
        set(move |edit| change(edit, item, value))
    })
    .stretch(true)
    .into_element()
}

fn words<'a>(editor: &'a Editor, i: usize, text: &'a Text) -> View<'a> {
    const LOOKS: [(Look, &str); 3] = [
        (Look::Plain, "text-plain"),
        (Look::Box, "text-box"),
        (Look::Title, "text-title"),
    ];
    const MOTIONS: [(Motion, &str); 5] = [
        (Motion::None, "motion-none"),
        (Motion::Fade, "motion-fade"),
        (Motion::Rise, "motion-rise"),
        (Motion::Pop, "motion-pop"),
        (Motion::Type, "motion-type"),
    ];
    let drag =
        |name, change: Arc<dyn Fn(&mut Edit) + Send + Sync>| Message::Set(Set(Some(name), change));
    let mut page = column![
        choice(
            &LOOKS,
            text.look,
            |edit, i, look| {
                if let Some(text) = edit.texts.get_mut(i) {
                    text.look = look;
                }
            },
            i
        ),
        heading("text-motion"),
        choice(
            &MOTIONS,
            text.motion,
            |edit, i, motion| {
                if let Some(text) = edit.texts.get_mut(i) {
                    text.motion = motion;
                }
            },
            i
        ),
        enz_slider(
            24.0..=if text.picture.is_some() { 600. } else { 160. },
            text.size,
            move |size| drag(
                "text-size",
                Arc::new(move |edit: &mut Edit| {
                    if let Some(text) = edit.texts.get_mut(i) {
                        text.size = size;
                    }
                })
            )
        )
        .on_release(Message::Settle)
        .label(&tr("text-size"))
        .show_value(true)
        .value_format(|size| format!("{size:.0}"))
        .into_element(),
    ]
    .spacing(12);
    if let Some(held) = editor.hold(i)
        && let Some(clip) = editor.project.edit.clips.get(held)
    {
        page = page.push(
            enz_slider(1.0..=8., clip.length() as f32, move |seconds| {
                drag(
                    "text-length",
                    Arc::new(move |edit: &mut Edit| {
                        if let Some(clip) = edit.clips.get_mut(held) {
                            clip.speed = (clip.end - clip.start) / f64::from(seconds);
                        }
                    }),
                )
            })
            .on_release(Message::Settle)
            .label(&tr("text-length"))
            .show_value(true)
            .value_format(|seconds| format!("{seconds:.1} s"))
            .into_element(),
        );
    }
    page.push(heading("text-hint"))
        .push(
            enz_button(tr("text-remove"), Message::Remove)
                .kind(ButtonKind::Secondary)
                .icon("trash-2")
                .fill_width(true)
                .into_element(),
        )
        .into()
}

const POINTS: [(Point, &str, &str); 4] = [
    (Point::Arrow, "point-arrow", "move-up-right"),
    (Point::Spotlight, "point-spotlight", "lightbulb"),
    (Point::Blur, "point-blur", "eye-off"),
    (Point::Magnifier, "point-magnifier", "zoom-in"),
];

fn signs<'a>(studio: &'a Studio, editor: &'a Editor) -> View<'a> {
    let buttons = POINTS.map(|(kind, label, icon)| {
        enz_button(tr(label), Message::AddSign(kind))
            .kind(ButtonKind::Secondary)
            .size(ButtonSize::Sm)
            .icon(icon)
            .fill_width(true)
            .into_element()
    });
    let [arrow, light, blur, lens] = buttons;
    column![
        heading("point-out"),
        row![arrow, light].spacing(6),
        row![blur, lens].spacing(6),
    ]
    .push(privacy_section(studio, editor))
    .spacing(8)
    .into()
}

fn button(label: &'static str, message: Message, kind: ButtonKind) -> View<'static> {
    enz_button(tr(label), message)
        .kind(kind)
        .size(ButtonSize::Sm)
        .fill_width(true)
        .into_element()
}

// Optional local-OCR private data finder, hidden when OCR is unavailable.
fn privacy_section<'a>(studio: &'a Studio, editor: &'a Editor) -> Option<View<'a>> {
    let review = column![
        heading("privacy-limited"),
        row![
            button(
                "privacy-prev",
                Message::JumpCover(false),
                ButtonKind::Secondary
            ),
            button(
                "privacy-next",
                Message::JumpCover(true),
                ButtonKind::Secondary
            )
        ]
        .spacing(6)
    ]
    .spacing(6);
    if !studio.ocr_ready && editor.project.edit.private() {
        return Some(review.into());
    }
    if !studio.ocr_ready {
        return None;
    }
    let mut section = column![
        enz_button(tr("privacy-find"), Message::FindPrivate)
            .kind(ButtonKind::Secondary)
            .size(ButtonSize::Sm)
            .icon("shield")
            .fill_width(true)
            .enabled(!editor.privacy_scanning)
            .into_element()
    ]
    .spacing(8);
    section = section.push(heading("privacy-scope")).push(
        enz_button(
            tr(if editor.picking {
                "privacy-click"
            } else {
                "privacy-pick"
            }),
            Message::PickWord,
        )
        .kind(ButtonKind::Secondary)
        .size(ButtonSize::Sm)
        .fill_width(true)
        .enabled(!editor.privacy_scanning)
        .into_element(),
    );
    section = section.push(review);
    if editor.privacy_scanning {
        section = section.push(button(
            "export-cancel",
            Message::CancelScan,
            ButtonKind::Secondary,
        ));
        section = section.push(
            enz_text(format!(
                "{} {}%",
                tr("privacy-scanning"),
                editor.privacy_progress
            ))
            .into_element(),
        );
    } else if let Some(found) = &editor.privacy_found {
        match found {
            Err(key) => section = section.push(heading(key)),
            Ok(scan) if scan.suggestions.is_empty() => {
                section = section.push(heading("privacy-none"))
            }
            Ok(scan) => {
                if scan
                    .suggestions
                    .iter()
                    .all(|t| t.kind == privacy::Kind::Selected)
                {
                    return Some(
                        section
                            .push(button(
                                "privacy-everywhere",
                                Message::AcceptAllPrivate,
                                ButtonKind::Accent,
                            ))
                            .push(button(
                                "privacy-dismiss",
                                Message::DismissPrivate(None),
                                ButtonKind::Secondary,
                            ))
                            .into(),
                    );
                }
                let count = scan.suggestions.len().to_string();
                section = section.push(
                    row![
                        enz_button(
                            tr_with("privacy-blur-all", &[("count", &count)]),
                            Message::AcceptAllPrivate
                        )
                        .kind(ButtonKind::Accent)
                        .size(ButtonSize::Sm)
                        .fill_width(true)
                        .into_element(),
                        enz_button(tr("privacy-dismiss"), Message::DismissPrivate(None))
                            .kind(ButtonKind::Quiet)
                            .size(ButtonSize::Sm)
                            .into_element(),
                    ]
                    .spacing(6),
                );
                for (i, item) in scan.suggestions.iter().enumerate() {
                    let kind_label = tr(match item.kind {
                        privacy::Kind::Email => "privacy-email",
                        privacy::Kind::Number => "privacy-number",
                        privacy::Kind::Key => "privacy-key",
                        privacy::Kind::Selected => "privacy-selected",
                    });
                    let time = item
                        .signs
                        .first()
                        .map_or(0., |s| editor.project.edit.video_time(s.start));
                    let label = format!("{kind_label} · {time:.1}s");
                    section = section.push(
                        row![
                            enz_button(label, Message::Timeline(Change::Seek(time)))
                                .kind(ButtonKind::Quiet)
                                .size(ButtonSize::Sm)
                                .into_element(),
                            Space::new().width(Fill),
                            enz_button(tr("privacy-blur-one"), Message::AcceptPrivate(i))
                                .kind(ButtonKind::Secondary)
                                .size(ButtonSize::Sm)
                                .into_element(),
                            enz_button(tr("privacy-dismiss"), Message::DismissPrivate(Some(i)))
                                .kind(ButtonKind::Quiet)
                                .size(ButtonSize::Sm)
                                .icon("x")
                                .icon_position(ButtonIconPosition::Only)
                                .aria_label(tr("privacy-dismiss"))
                                .into_element(),
                        ]
                        .spacing(6)
                        .align_y(Alignment::Center),
                    );
                }
            }
        }
    }
    Some(section.into())
}

fn pointed(editor: &Editor, i: usize, sign: Sign) -> View<'_> {
    const KINDS: [(Point, &str); 4] = [
        (POINTS[0].0, POINTS[0].1),
        (POINTS[1].0, POINTS[1].1),
        (POINTS[2].0, POINTS[2].1),
        (POINTS[3].0, POINTS[3].1),
    ];
    let still = editor.project.recording.source == SourceKind::Picture;
    let line = (sign.kind == Point::Blur).then(|| {
        let height = (36. * editor.project.recording.scale
            / f64::from(editor.project.recording.height.max(1)))
        .min(1.);
        enz_button(
            tr("point-line"),
            set(move |edit| {
                if let Some(sign) = edit.signs.get_mut(i) {
                    let top = (f64::midpoint(sign.from[1], sign.to[1]) - height / 2.)
                        .clamp(0., 1. - height);
                    sign.from[1] = top;
                    sign.to[1] = top + height;
                }
            }),
        )
        .kind(ButtonKind::Secondary)
        .fill_width(true)
        .into_element()
    });
    column![
        if sign.solid {
            heading("privacy-cover")
        } else {
            choice(
                &KINDS,
                sign.kind,
                |edit, i, kind| {
                    if let Some(sign) = edit.signs.get_mut(i) {
                        sign.kind = kind;
                    }
                },
                i,
            )
        },
        heading(if still {
            "point-hint-picture"
        } else {
            "point-hint"
        }),
    ]
    .push(line)
    .push((!still && sign.kind == Point::Blur).then(|| {
        let start = editor.project.edit.video_time(sign.start);
        let end = editor.project.edit.video_time(sign.end);
        column![
            seconds(
                "cover-length",
                end - start,
                [SHORTEST, editor.length() - start],
                move |len| Change::Pull(Item::Sign(i), Part::End, [start, start + len])
            ),
            if editor.privacy_scanning {
                button("export-cancel", Message::CancelScan, ButtonKind::Secondary)
            } else {
                button("cover-follow", Message::FollowCover, ButtonKind::Secondary)
            },
            heading("privacy-limited")
        ]
        .spacing(8)
    }))
    .push(
        enz_button(tr("point-remove"), Message::Remove)
            .kind(ButtonKind::Secondary)
            .icon("trash-2")
            .fill_width(true)
            .into_element(),
    )
    .spacing(12)
    .into()
}

fn texts<'a>(studio: &'a Studio, editor: &'a Editor) -> View<'a> {
    const LOOKS: [(Look, &str); 2] = [(Look::Box, "text-box"), (Look::Plain, "text-plain")];
    const PLACES: [(Place, &str); 2] = [(Place::Bottom, "place-bottom"), (Place::Top, "place-top")];
    let button = |label, icon, message| {
        enz_button(tr(label), message)
            .kind(ButtonKind::Secondary)
            .icon(icon)
            .fill_width(true)
            .into_element()
    };
    let edit = &editor.project.edit;
    let style = &edit.style.captions;
    let mut page = column![
        button("add-text", "type", Message::AddText),
        button("add-badge", "keyboard", Message::AddBadge)
    ]
    .spacing(12);
    // One of each is enough.
    if edit.title(false).is_none() {
        page = page.push(button(
            "add-title",
            "panel-top",
            Message::AddTitle(Side::Start),
        ));
    }
    if edit.title(true).is_none() {
        page = page.push(button(
            "add-end",
            "panel-bottom",
            Message::AddTitle(Side::End),
        ));
    }
    page = page.push(signs(studio, editor)).push(heading("captions"));
    if editor.cue_unreadable {
        page = page.push(heading("cue-unreadable"));
    } else if editor.invalid_cues {
        page = page.push(heading("cue-error"));
    }
    if let Some(content) = &editor.cues {
        return page
            .push(heading("cue-help"))
            .push(
                iced::widget::text_editor(content)
                    .height(230)
                    .on_action(Message::Cue),
            )
            .push(button("cue-save", "check", Message::ApplyCues))
            .push(button("export-cancel", "x", Message::CancelCues))
            .into();
    }
    if !matches!(editor.listening, Some(Ok(()))) {
        page = page
            .push(button("cue-edit", "list", Message::EditCues))
            .push(button("cue-open", "folder-open", Message::OpenCues));
    }
    if edit.captions.is_empty() {
        let has_speech = editor.heard[0]
            || (editor.project.recording.source == SourceKind::Video && editor.heard[1]);
        return match editor.listening {
            _ if !has_speech => page.push(heading("captions-mute")),
            Some(Ok(())) => page.push(heading("captions-busy")),
            state => page
                .push(button("captions-write", "mic", Message::Listen))
                .push(state.and_then(Result::err).map(|silence| {
                    heading(match silence {
                        Silence::Nothing => "captions-nothing",
                        Silence::Missing => "captions-missing",
                        Silence::Declined => "captions-declined",
                        Silence::Failed => "captions-failed",
                    })
                })),
        }
        .into();
    }
    page = page.push(switch("captions-show", style.visible, |on| {
        set(move |edit| edit.style.captions.visible = on)
    }));
    if !style.visible {
        return page.into();
    }
    page = page
        .push(choice(
            &LOOKS,
            style.look,
            |edit, _, look| edit.style.captions.look = look,
            0,
        ))
        .push(slider(
            "text-size",
            24.0..=80.,
            style.size,
            |v| format!("{v:.0}"),
            |e, v| e.style.captions.size = v,
        ))
        .push(switch("captions-words", style.words, |on| {
            set(move |edit| edit.style.captions.words = on)
        }))
        .push(heading("captions-place"))
        .push(choice(
            &PLACES,
            style.place,
            |edit, _, place| edit.style.captions.place = place,
            0,
        ));
    if editor.playing.is_none() {
        let pauses = editor.pauses().len();
        if pauses > 0 {
            page = page.push(
                enz_button(
                    format!("{} ({pauses})", tr("captions-cut-pauses")),
                    Message::CutPauses,
                )
                .kind(ButtonKind::Secondary)
                .icon("scissors")
                .fill_width(true)
                .tooltip(tr("captions-pause-tip"))
                .into_element(),
            );
        }
        let count = crate::captions::fillers(edit).len();
        if count > 0 {
            page = page.push(
                enz_button(
                    format!("{} ({count})", tr("captions-cut-fillers")),
                    Message::CutFillers,
                )
                .kind(ButtonKind::Secondary)
                .icon("scissors")
                .fill_width(true)
                .tooltip(tr("captions-cut-estimate"))
                .into_element(),
            );
        }
    }
    let source = edit.source_time(editor.at);
    if editor.playing.is_none()
        && let Some((i, line)) = edit
            .captions
            .iter()
            .enumerate()
            .find(|(_, c)| source >= c.start && source < c.end)
    {
        let n =
            crate::captions::word_at(&line.text, (source - line.start) / (line.end - line.start));
        if let Some(word) = line.text.split_whitespace().nth(n) {
            let short: String = word.chars().take(18).collect();
            page = page.push(
                enz_button(
                    format!("{} “{}”", tr("captions-cut-word"), short),
                    Message::CutWord(i, n),
                )
                .kind(ButtonKind::Secondary)
                .icon("scissors")
                .fill_width(true)
                .tooltip(tr("captions-cut-estimate"))
                .into_element(),
            );
        }
    }
    let mut lines = column![].spacing(6);
    for (i, caption) in edit.captions.iter().enumerate() {
        let at = edit.video_time(caption.start);
        lines = lines.push(
            row![
                container(
                    enz_button(clock(at), Message::Timeline(timeline::Change::Seek(at)))
                        .kind(ButtonKind::Quiet)
                        .size(ButtonSize::Sm)
                )
                .width(60),
                enz_text_field("", "", &caption.text, move |words| {
                    let change = move |edit: &mut Edit| {
                        if let Some(caption) = edit.captions.get_mut(i) {
                            caption.text.clone_from(&words);
                        }
                    };
                    Message::Set(Set(Some("caption"), Arc::new(change)))
                })
                .on_blur(Message::Settle)
                .id(Id::from(format!("caption-{i}")))
                .aria_label(tr("captions-line"))
                .into_element(),
                enz_button(tr("captions-cut"), Message::CutLine(i))
                    .kind(ButtonKind::Quiet)
                    .size(ButtonSize::Sm)
                    .icon("scissors")
                    .icon_position(ButtonIconPosition::Only)
                    .aria_label(tr("captions-cut"))
                    .tooltip(tr("captions-cut"))
                    .into_element(),
            ]
            .spacing(4)
            .align_y(Alignment::Center),
        );
    }
    page.push(lines).into()
}

fn person(editor: &Editor) -> View<'_> {
    const LAYOUTS: [(CameraLayout, &str); 3] = [
        (CameraLayout::Corner, "camera-in-corner"),
        (CameraLayout::Beside, "camera-beside"),
        (CameraLayout::Full, "camera-full"),
    ];
    const CORNERS: [(Corner, &str, &str); 4] = [
        (Corner::TopLeft, "corner-top-left", "arrow-up-left"),
        (Corner::TopRight, "corner-top-right", "arrow-up-right"),
        (Corner::BottomLeft, "corner-bottom-left", "arrow-down-left"),
        (
            Corner::BottomRight,
            "corner-bottom-right",
            "arrow-down-right",
        ),
    ];
    let edit = &editor.project.edit;
    let style = edit.style.camera;
    let toggle = |label, on, change: fn(&mut Edit, bool)| {
        switch(label, on, move |on| set(move |edit| change(edit, on)))
    };
    let mut page = column![toggle("camera-show", style.visible, |edit, on| {
        edit.style.camera.visible = on;
    })]
    .spacing(12);
    if !style.visible {
        return page.into();
    }
    let whole = choice(
        &LAYOUTS,
        style.layout,
        |edit, _, layout| edit.style.camera.layout = layout,
        0,
    );
    page = page.push(whole);
    if let Some(Item::Clip(i)) = editor.selected
        && let Some(clip) = edit.clips.get(i)
        && edit.clips.len() > 1
    {
        page = page.push(heading("camera-part")).push(choice(
            &LAYOUTS,
            clip.camera.unwrap_or(style.layout),
            |edit, i, layout| {
                let usual = edit.style.camera.layout == layout;
                if let Some(clip) = edit.clips.get_mut(i) {
                    clip.camera = (!usual).then_some(layout);
                }
            },
            i,
        ));
    }
    let parts = edit.clips.iter().filter_map(|clip| clip.camera);
    let layouts: Vec<_> = parts.chain([style.layout]).collect();
    let corner = layouts.contains(&CameraLayout::Corner);
    if corner {
        let corners = CORNERS.map(|(_, id, icon)| SwitcherPage::new(id, tr(id)).with_icon(icon));
        let chosen = CORNERS.iter().position(|(c, ..)| *c == style.corner);
        page = page.push(
            enz_view_switcher(corners.to_vec(), chosen.unwrap_or(3), |i| {
                let corner = CORNERS.get(i).map_or(Corner::BottomRight, |(c, ..)| *c);
                set(move |edit| edit.style.camera.corner = corner)
            })
            .icons_only(true)
            .stretch(true)
            .aria_label(tr("camera-corner"))
            .into_element(),
        );
    }
    if layouts.iter().any(|layout| *layout != CameraLayout::Full) {
        page = page.push(slider(
            "camera-size",
            0.12..=0.6,
            style.size,
            percent,
            |e, v| e.style.camera.size = v,
        ));
    }
    if corner {
        page = page
            .push(toggle("camera-round", style.round, |edit, on| {
                edit.style.camera.round = on;
            }))
            .push(toggle("camera-dodges", style.dodges, |edit, on| {
                edit.style.camera.dodges = on;
            }))
            .push(toggle("camera-shrinks", style.shrinks, |edit, on| {
                edit.style.camera.shrinks = on;
            }));
    }
    page.push(toggle("camera-mirrored", style.mirrored, |edit, on| {
        edit.style.camera.mirrored = on;
    }))
    .into()
}

static WAVES: LazyLock<Vec<(Background, image::Handle)>> = LazyLock::new(|| {
    let drawn = |choice| match choice {
        Background::Waves { colors, angle } => {
            let size = [168, 96];
            let pixels = looks::waves(&colors, angle, size);
            let picture = image::Handle::from_rgba(size[0], size[1], pixels);
            Some((choice, picture))
        }
        _ => None,
    };
    BACKGROUNDS.into_iter().filter_map(drawn).collect()
});

// `alone` when a picture without a background is only the picture itself.
fn swatch<'a>(number: usize, choice: &Background, selected: bool, alone: bool) -> View<'a> {
    let (background, name) = match choice {
        Background::Gradient { colors, angle } => {
            let color = |[r, g, b]: [u8; 3]| Color::from_rgb8(r, g, b);
            let fill = gradient::Linear::new(Radians::from(iced::Degrees(angle + 90.)))
                .add_stop(0., color(colors[0]))
                .add_stop(0.5, color(colors[1]))
                .add_stop(1., color(colors[2]));
            (
                Some(iced::Background::from(fill)),
                tr_with("background-number", &[("number", &number.to_string())]),
            )
        }
        Background::Waves { .. } => (
            None,
            tr_with("background-number", &[("number", &number.to_string())]),
        ),
        _ => (None, tr("background-none")),
    };
    let drawn = WAVES.iter().find(|(known, _)| known == choice);
    let drawn = drawn.map(|(_, picture)| picture.clone());
    let plain = background.is_none() && drawn.is_none();
    let inside: View<'a> = if let Some(picture) = drawn {
        image(picture)
            .width(Fill)
            .height(32)
            .content_fit(ContentFit::Cover)
            .border_radius(6.)
            .into()
    } else if plain {
        enz_icon("ban").size(16.).into_element()
    } else {
        Space::new().into()
    };
    let cell = container(inside)
        .center_x(Fill)
        .align_y(Alignment::Center)
        .height(32)
        .style(move |theme| container::Style {
            background: background.or_else(|| Some(palette(theme).surface_alt.into())),
            border: iced::Border {
                color: palette(theme).border,
                width: if plain { 1. } else { 0. },
                radius: 6.0.into(),
            },
            ..Default::default()
        });
    let choice = choice.clone();
    enz_pressable(
        cell.into(),
        set(move |edit| {
            edit.style.background = choice.clone();
            if alone && choice == Background::None {
                edit.style.shape = Shape::Original;
            }
        }),
    )
    .selected(selected)
    .selectable(true)
    .aria_label(name)
    .padding(3)
    .radius(9.)
    .min_height(0.)
    .width(Fill)
    .into_element()
}

fn pointer(edit: &Edit) -> View<'_> {
    let style = &edit.style;
    let mut page = column![switch("pointer-show", style.cursor_visible, |on| set(
        move |edit| {
            edit.style.cursor_visible = on;
        }
    ))]
    .spacing(12);
    if style.cursor_visible {
        page = page
            .push(slider(
                "pointer-size",
                0.5..=4.,
                style.cursor_size,
                times,
                |e, v| {
                    e.style.cursor_size = v;
                },
            ))
            .push(slider(
                "pointer-calm",
                0.0..=1.,
                style.cursor_smoothing,
                percent,
                |e, v| e.style.cursor_smoothing = v,
            ))
            .push(switch("pointer-loop", style.cursor_loop, |on| {
                set(move |edit| edit.style.cursor_loop = on)
            }))
            .push(switch("pointer-hides", style.cursor_hides, |on| {
                set(move |edit| {
                    edit.style.cursor_hides = on;
                })
            }))
            .push(switch(
                "pointer-ring",
                style.click_effect == ClickEffect::Ring,
                |on| {
                    let effect = if on {
                        ClickEffect::Ring
                    } else {
                        ClickEffect::None
                    };
                    set(move |edit| edit.style.click_effect = effect)
                },
            ));
    }
    page.push(switch("click-sound", style.click_sound, |on| {
        set(move |edit| edit.style.click_sound = on)
    }))
    .into()
}

fn zoomed(i: usize, change: impl Fn(&mut Zoom) + Send + Sync + 'static) -> Arc<EditChange> {
    Arc::new(move |edit: &mut Edit| {
        if let Some(zoom) = edit.zooms.get_mut(i) {
            change(zoom);
            zoom.automatic = false;
        }
    })
}

fn one_zoom(editor: &Editor, i: usize, zoom: Zoom) -> View<'_> {
    const PACES: [(Pace, &str); 3] = [
        (Pace::Slow, "zoom-slow"),
        (Pace::Normal, "zoom-normal"),
        (Pace::Fast, "zoom-fast"),
    ];
    let item = Item::Zoom(i);
    let edit = &editor.project.edit;
    let stays = matches!(zoom.focus, Focus::Point { .. });
    let whose = if zoom.automatic {
        "zoom-automatic"
    } else {
        "zoom-by-hand"
    };
    // Retain the centre actually visible at the old strength, including
    // when an edge previously constrained the requested centre.
    let mut focus = zoom.focus;
    if let Focus::Point { x, y } = focus {
        let stage = editor.plan.stage();
        let held = stage.hold(stage.place([x, y]), zoom.scale);
        let [x, y] =
            [0, 1].map(|i| ((held[i] - stage.frame[i]) / stage.frame[i + 2]).clamp(0., 1.));
        focus = Focus::Point { x, y };
    }
    let [low, high] = preview::ZOOMS.map(|v| v as f32);
    let mut page = column![
        heading(whose),
        enz_slider(low..=high, zoom.scale as f32, move |value| {
            let change = zoomed(i, move |zoom| {
                zoom.scale = f64::from(value);
                zoom.focus = focus;
            });
            Message::Set(Set(Some("zoom-size"), change))
        })
        .on_release(Message::Settle)
        .label(&tr("zoom-size"))
        .show_value(true)
        .value_format(times)
        .into_element(),
    ]
    .push(editor.has_pointer().then(|| {
        let here = editor.plan.path().at((zoom.start + zoom.end) / 2.);
        let recording = &editor.project.recording;
        let point = Focus::Point {
            x: here[0] / f64::from(recording.width),
            y: here[1] / f64::from(recording.height),
        };
        let pages = ["zoom-follow", "zoom-stay"].map(|id| SwitcherPage::new(id, tr(id)));
        enz_view_switcher(pages.to_vec(), usize::from(stays), move |choice| {
            if choice == 0 {
                let change = zoomed(i, |zoom| zoom.focus = Focus::Pointer);
                Message::Set(Set(None, change))
            } else {
                Message::ZoomStay(point)
            }
        })
        .stretch(true)
        .into_element()
    }))
    .spacing(12);
    let pages = PACES.map(|(_, id)| SwitcherPage::new(id, tr(id)));
    let pace = PACES.iter().position(|(pace, _)| *pace == zoom.pace);
    page = page.push(heading("zoom-pace")).push(
        enz_view_switcher(pages.to_vec(), pace.unwrap_or(1), move |choice| {
            let change = zoomed(i, move |zoom| zoom.pace = PACES[choice.min(2)].0);
            Message::Set(Set(None, change))
        })
        .stretch(true)
        .into_element(),
    );
    if stays {
        let framing = editor.framed().is_some();
        page = page.push(heading(if framing {
            "zoom-stay-hint"
        } else {
            "zoom-stay-set"
        }));
        let label = tr(if framing { "zoom-done" } else { "zoom-choose" });
        page = page.push(
            enz_button(label, Message::Framing(!framing))
                .kind(if framing {
                    ButtonKind::Accent
                } else {
                    ButtonKind::Secondary
                })
                .fill_width(true)
                .into_element(),
        );
    }
    if let Some([start, end]) = span(edit, item) {
        let near = |i: Option<usize>| i.and_then(|i| span(edit, Item::Zoom(i)));
        let low = near(i.checked_sub(1)).map_or(0., |[_, end]| end);
        let high = near(Some(i + 1)).map_or(edit.length(), |[start, _]| start);
        let long = end - start;
        page = page
            .push(seconds(
                "zoom-start",
                start,
                [low, high - long],
                move |start| Change::Pull(item, Part::Middle, [start, start + long]),
            ))
            .push(seconds(
                "zoom-length",
                long,
                [SHORTEST, high - start],
                move |long| Change::Pull(item, Part::End, [start, start + long]),
            ));
    }
    let button = |icon, label, message, enabled| {
        enz_button(tr(label), message)
            .kind(ButtonKind::Secondary)
            .icon(icon)
            .enabled(enabled)
            .fill_width(true)
            .into_element()
    };
    let several = edit.zooms.len() > 1;
    page.push(button(
        "copy-check",
        "zoom-alike",
        Message::ZoomAlike,
        several,
    ))
    .push(
        row![
            button(
                "rotate-ccw",
                "zoom-reset",
                Message::ZoomReset,
                !zoom.automatic
            ),
            button("trash-2", "remove", Message::Remove, true),
        ]
        .spacing(8),
    )
    .into()
}

fn seconds<'a>(
    label: &'static str,
    value: f64,
    [low, high]: [f64; 2],
    change: impl Fn(f64) -> Change + 'a,
) -> View<'a> {
    row![
        enz_text(tr(label)).size(TextSize::Footnote).into_element(),
        iced::widget::space::horizontal(),
        enz_stepper(value, move |value| Message::Timeline(change(value)))
            .min((low * 10.).ceil() / 10.)
            .max((high.max(low) * 10.).floor() / 10.)
            .step(0.1)
            .decimals(1)
            .size(StepperSize::Sm)
            .id_prefix(label)
            .aria_label(tr(label))
            .into_element(),
    ]
    .align_y(iced::Center)
    .into()
}

fn audio(editor: &Editor) -> View<'_> {
    let mut page = column![heading("audio-mix")].spacing(12);
    let edit = &editor.project.edit;
    for (i, label) in ["voice", "sound"].into_iter().enumerate() {
        if editor.recorded[i] && !editor.heard[i] {
            let muted = [edit.voice, edit.sound][i] == 0.;
            let name = tr(label);
            let mut missing = row![
                enz_text(tr_with(
                    if muted {
                        "input-muted"
                    } else {
                        "input-missing"
                    },
                    &[("name", &name)]
                ))
                .tone(TextTone::Muted)
                .into_element()
            ]
            .spacing(8)
            .align_y(iced::Center);
            if !muted {
                missing = missing.push(button(
                    "input-mute",
                    set(move |edit| {
                        if i == 0 {
                            edit.voice = 0.;
                        } else {
                            edit.sound = 0.;
                        }
                    }),
                    ButtonKind::Secondary,
                ));
            }
            page = page.push(missing);
        }
    }
    if editor.heard[0] {
        page = page.push(slider("voice", 0.0..=2., edit.voice, percent, |e, v| {
            e.voice = v;
        }));
        page = page.push(switch("clean", edit.clean, |on| {
            set(move |edit| edit.clean = on)
        }));
    }
    if editor.heard[1] {
        page = page.push(slider("sound", 0.0..=2., edit.sound, percent, |e, v| {
            e.sound = v;
        }));
    }
    {
        page = page.push(button(
            if editor.narration.is_some() {
                "voice-finish"
            } else {
                "voice-add"
            },
            Message::Narrate,
            ButtonKind::Secondary,
        ));
        if edit.narration.is_some() {
            if edit.voice_start().is_none() {
                page = page.push(enz_text(tr("voice-outside")).into_element());
            }
            page = page.push(button(
                "voice-remove",
                set(|e| e.narration = None),
                ButtonKind::Secondary,
            ))
        }
        page = page.push(switch("voice-even", edit.even, |on| {
            set(move |e| e.even = on)
        }));
        page = page.push(heading("music")).push(music(edit));
        if let Some(music) = &edit.music {
            page = page.push(slider(
                "music-volume",
                0.0..=2.,
                music.volume,
                percent,
                |edit, value| {
                    if let Some(music) = &mut edit.music {
                        music.volume = value;
                    }
                },
            ));
        }
    }

    page = page.push(heading("audio-part"));
    if let Some(Item::Clip(i)) = editor.selected
        && let Some(clip) = edit.clips.get(i)
    {
        page = page.push(
            enz_text(format!("{:.1} s – {:.1} s", clip.start, clip.end))
                .tone(TextTone::Muted)
                .into_element(),
        );
        let audio = clip.audio;
        page = page.push(switch("part-mute", audio.muted, move |on| {
            set(move |e| {
                if let Some(c) = e.clips.get_mut(i) {
                    c.audio.muted = on
                }
            })
        }));
        for (key, value, max) in [
            ("part-volume", audio.volume, 2.),
            ("fade-in", audio.fade_in, 5.),
            ("fade-out", audio.fade_out, 5.),
        ] {
            page = page.push(
                enz_slider(0.0..=max, value, move |v| {
                    Message::Set(Set(
                        Some(key),
                        Arc::new(move |e: &mut Edit| {
                            if let Some(c) = e.clips.get_mut(i) {
                                match key {
                                    "part-volume" => c.audio.volume = v,
                                    "fade-in" => c.audio.fade_in = v,
                                    _ => c.audio.fade_out = v,
                                }
                            }
                        }),
                    ))
                })
                .step(0.05)
                .on_release(Message::Settle)
                .label(&tr(key))
                .show_value(true)
                .value_format(move |_| {
                    if key == "part-volume" {
                        percent(value)
                    } else {
                        format!("{value:.2} s")
                    }
                })
                .into_element(),
            );
        }
    } else {
        page = page.push(
            enz_text(tr("audio-select"))
                .tone(TextTone::Muted)
                .into_element(),
        );
    }
    page.into()
}

fn zooming(editor: &Editor) -> View<'_> {
    let mut page = column![].spacing(12);
    if let Some(item @ Item::Clip(_)) = editor.selected
        && let Some([start, end]) = span(&editor.project.edit, item)
    {
        page = page.push(
            enz_text(format!("{start:.1} s  –  {end:.1} s"))
                .tone(TextTone::Muted)
                .into_element(),
        );
    }
    if let Some((i, zoom)) = editor.zoom() {
        page = page.push(one_zoom(editor, i, zoom));
    } else {
        if let Some(Item::Clip(i)) = editor.selected
            && let Some(clip) = editor.project.edit.clips.get(i)
        {
            let speed = clip.speed as f32;
            page = page.push(
                enz_slider(0.5..=16., speed, move |value| {
                    let change = move |edit: &mut Edit| {
                        if let Some(clip) = edit.clips.get_mut(i) {
                            clip.speed = f64::from(value);
                            clip.still = false;
                        }
                    };
                    Message::Set(Set(Some("clip-speed"), Arc::new(change)))
                })
                .step(0.25)
                .step_marks(false)
                .on_release(Message::Settle)
                .label(&tr("clip-speed"))
                .show_value(true)
                .value_format(move |_| times(speed))
                .into_element(),
            );
            if editor.project.edit.clips.len() > 1 {
                page = page.push(
                    enz_button(tr("clip-remove"), Message::Remove)
                        .kind(ButtonKind::Secondary)
                        .icon("trash-2")
                        .fill_width(true)
                        .into_element(),
                );
            }
        }
        let hurry = Hurry::of(&editor.project.edit);
        let selected = if hurry.typing {
            2
        } else {
            usize::from(hurry.still)
        };
        page = page
            .push(heading("timing-strength"))
            .push(
                enz_view_switcher(
                    ["timing-original", "timing-gentle", "timing-strong"]
                        .into_iter()
                        .map(|id| SwitcherPage::new(id, tr(id)))
                        .collect::<Vec<_>>(),
                    selected,
                    |i| {
                        Message::Hurry(Hurry {
                            still: i != 0,
                            typing: i == 2,
                        })
                    },
                )
                .into_element(),
            )
            .push(
                enz_button(tr("zoom-again"), Message::ZoomByItself)
                    .kind(ButtonKind::Secondary)
                    .icon("mouse-pointer-click")
                    .fill_width(true)
                    .into_element(),
            );
        page = page.push(slider(
            "motion-blur",
            0.0..=1.,
            editor.project.edit.style.motion_blur,
            percent,
            |e, v| e.style.motion_blur = v,
        ));
        if editor.project.edit.zooms.iter().any(|zoom| zoom.automatic) {
            page = page.push(
                enz_button(tr("clear-auto"), Message::ClearAuto)
                    .kind(ButtonKind::Secondary)
                    .icon("zoom-out")
                    .fill_width(true)
                    .into_element(),
            );
        }
    }
    page.into()
}

fn export<'a>(studio: &'a Studio, editor: &'a Editor) -> View<'a> {
    let mut options = column![].spacing(12);
    if let Some((_, _, saved)) = &studio.retry_choice {
        let pages = ["retry-screen", "retry-saved"].map(|key| SwitcherPage::new(key, tr(key)));
        options = options.push(heading("retry-which")).push(
            enz_view_switcher(pages.to_vec(), usize::from(*saved), |i| {
                Message::RetryVersion(i == 1)
            })
            .stretch(true)
            .into_element(),
        );
    }
    if editor.pending() && !matches!(studio.export, Some(Export::Running(_))) {
        return options
            .push(
                column![
                    heading("privacy-pending"),
                    heading("privacy-kept"),
                    button(
                        if editor.privacy_scanning {
                            "privacy-wait"
                        } else {
                            "privacy-review-now"
                        },
                        Message::WaitScan,
                        ButtonKind::Accent
                    ),
                    button(
                        if editor.privacy_scanning {
                            "privacy-skip"
                        } else {
                            "privacy-accepted-only"
                        },
                        Message::ExportAccepted,
                        ButtonKind::Secondary
                    )
                ]
                .spacing(12),
            )
            .into();
    }
    if studio.retry_choice.is_some() {
        return options
            .push(button("export-start", Message::Export, ButtonKind::Accent))
            .into();
    }
    const SIZES: [(u32, &str); 3] = [(1080, "1080p"), (1440, "1440p"), (2160, "4K")];
    const RATES: [(u32, &str); 3] = [(15, "15"), (30, "30"), (60, "60")];
    // Larger ones are too heavy to send around.
    const GIF_SIZES: [(u32, &str); 3] = [(360, "360p"), (480, "480p"), (720, "720p")];

    const FORMATS: [(Format, &str); 4] = [
        (Format::Mp4, "MP4"),
        (Format::WebM, "WebM"),
        (Format::Gif, "GIF"),
        (Format::ProRes, "ProRes"),
    ];
    let choice = |options: &[(u32, &'static str)], now: u32, message: fn(u32) -> Message| {
        let values: Vec<u32> = options.iter().map(|(value, _)| *value).collect();
        let pages = options
            .iter()
            .map(|(_, name)| SwitcherPage::new(*name, *name))
            .collect();
        let selected = values.iter().position(|v| *v == now).unwrap_or(0);
        enz_view_switcher(pages, selected, move |i| message(values[i]))
            .stretch(true)
            .into_element()
    };
    let button = |label, message, kind| {
        enz_button(tr(label), message)
            .kind(kind)
            .fill_width(true)
            .into_element()
    };
    let page = match &studio.export {
        Some(Export::Running(part)) => column![
            exporting(studio, *part),
            button(
                "export-cancel",
                Message::CancelExport,
                ButtonKind::Secondary
            ),
        ],
        state => {
            let still = editor.project.recording.source == SourceKind::Picture;
            let mut page = column![
                enz_text_field(
                    tr("export-name"),
                    "",
                    &editor.project.edit.name,
                    Message::Rename
                )
                .on_blur(Message::Settle)
                .id(Id::new("export-name"))
                .aria_label(tr("export-name"))
                .into_element()
            ];
            if editor.project.unchanged_video() {
                page = page.push(switch(
                    "export-original",
                    studio.settings.original,
                    Message::Original,
                ));
            }
            if !still && !(editor.project.unchanged_video() && studio.settings.original) {
                let settings = studio.settings;
                let formats = FORMATS.map(|(_, name)| SwitcherPage::new(name, name));
                let format = FORMATS.iter().position(|(f, _)| *f == settings.format);
                let (sizes, rates): (&[_], &[_]) = match settings.format {
                    Format::Gif => (&GIF_SIZES, &RATES),
                    _ => (&SIZES, &RATES),
                };
                page = page
                    .push(
                        enz_view_switcher(formats.to_vec(), format.unwrap_or(0), |i| {
                            Message::ExportFormat(FORMATS.get(i).map_or(Format::Mp4, |f| f.0))
                        })
                        .stretch(true)
                        .aria_label(tr("export-format"))
                        .into_element(),
                    )
                    .push({
                        let [w, h] = editor.plan.size(settings.short);
                        enz_text(format!("{} · {w} × {h} px", tr("export-size")))
                            .size(TextSize::Footnote)
                            .tone(TextTone::Muted)
                            .into_element()
                    })
                    .push(choice(sizes, settings.short, Message::ExportSize))
                    .push(heading("export-rate"))
                    .push(choice(rates, settings.rate, Message::ExportRate));
                if matches!(settings.format, Format::WebM | Format::Gif) {
                    page = page.push(heading(if settings.format == Format::Gif {
                        "export-gif-tip"
                    } else {
                        "export-slow"
                    }));
                } else if matches!(settings.format, Format::ProRes | Format::Mp4) {
                    let [w, h] = editor.plan.size(settings.short);
                    // ProRes 422 targets about 147 Mbit/s at 1080p30. Use a
                    // range because smooth backgrounds often compress well.
                    let pixels = f64::from(w)
                        * f64::from(h)
                        * (editor.length() * f64::from(settings.rate)).ceil()
                        / 1e6;
                    let size = if pixels * 0.30 >= 1000. {
                        format!("{:.1}–{:.1} GB", pixels * 0.00006, pixels * 0.00030)
                    } else {
                        format!(
                            "{:.0}–{:.0} MB",
                            (pixels * 0.06).ceil(),
                            (pixels * 0.30).ceil()
                        )
                    };
                    // CPU cost measured per megapixel. Allow for rendering,
                    // host contention and differences in screen detail.
                    let cores = std::thread::available_parallelism()
                        .map_or(4, |n| n.get())
                        .min(8);
                    let mp4 = settings.format == Format::Mp4;
                    let hardware = std::path::Path::new("/dev/nvidia0").exists()
                        || std::path::Path::new("/dev/dri/renderD128").exists();
                    let seconds = pixels
                        * if !mp4 {
                            0.04 / cores as f64
                        } else if hardware {
                            0.0012
                        } else {
                            0.024 / cores as f64
                        };
                    let setup = if mp4 { 2. } else { 0. };
                    let [least, most] = [seconds, seconds * 2.].map(|s| (s + setup).ceil());
                    let duration = if most < 100. {
                        format!("{least}–{most} s")
                    } else {
                        format!("{:.0}–{:.0} min", (least / 60.).ceil(), (most / 60.).ceil())
                    };
                    page = page.push(
                        enz_text(tr_with(
                            if mp4 { "export-mp4" } else { "export-prores" },
                            &[("size", &size), ("time", &duration)],
                        ))
                        .size(TextSize::Footnote)
                        .tone(TextTone::Muted)
                        .into_element(),
                    );
                }
                if !editor.project.edit.captions.is_empty() {
                    page = page.push(switch(
                        "export-captions",
                        settings.captions,
                        Message::ExportCaptions,
                    ));
                }
            }
            if !matches!(state, Some(Export::Done(..))) {
                let folder = near(studio.folder());
                page = page.push(
                    enz_text(tr_with("export-folder", &[("folder", &folder)]))
                        .size(TextSize::Footnote)
                        .tone(TextTone::Muted)
                        .into_element(),
                );
            }
            page = page.push(button(
                if still {
                    "export-picture"
                } else {
                    "export-start"
                },
                Message::Export,
                ButtonKind::Accent,
            ));
            match state {
                Some(Export::Done(path, ..) | Export::Partial(path, _)) => {
                    if let Some(Export::Done(_, Some(bytes))) = state {
                        let size = match *bytes as f64 {
                            n if n >= 1e9 => format!("{:.1} GB", n / 1e9),
                            n if n >= 1e6 => format!("{:.1} MB", n / 1e6),
                            n => format!("{:.0} KB", (n / 1e3).ceil()),
                        };
                        page = page.push(
                            enz_text(tr_with(
                                "export-measured",
                                &[
                                    (
                                        "file",
                                        &path.file_name().unwrap_or_default().to_string_lossy(),
                                    ),
                                    ("size", &size),
                                ],
                            ))
                            .size(TextSize::Footnote)
                            .tone(TextTone::Muted)
                            .into_element(),
                        );
                    }
                    if let Some(Export::Partial(_, notice)) = state {
                        page = page.push(heading(notice));
                    }
                    page = page.push(
                        enz_text(tr_with(
                            "export-done",
                            &[("folder", &near(path.parent().unwrap_or(path)))],
                        ))
                        .tone(TextTone::Muted)
                        .into_element(),
                    );
                    page = page.push(button(
                        if studio.copied { "copied" } else { "copy" },
                        Message::Copy(path.clone()),
                        ButtonKind::Secondary,
                    ));
                    page = page.push(button(
                        "show-in-files",
                        Message::ShowInFiles(path.clone()),
                        ButtonKind::Quiet,
                    ));
                }
                Some(Export::Failed(notice)) => page = page.push(heading(notice)),
                _ => {}
            }
            page
        }
    };
    page.spacing(12).width(Fill).into()
}

fn exporting(studio: &Studio, part: f32) -> View<'static> {
    let (part, label) = match studio.awaiting() {
        Some(percent) => (
            f32::from(percent) / 100.,
            tr_with("export-awaits", &[("percent", &percent.to_string())]),
        ),
        None => (part, left(part, studio.exporting.elapsed().as_secs_f32())),
    };
    enz_progress_bar(part).label(&label).into_element()
}

fn left(part: f32, passed: f32) -> String {
    if part < 0.04 || passed < 2. {
        return tr("export-busy");
    }
    let seconds = passed / part * (1. - part);
    if seconds > 90. {
        let minutes = (seconds / 60.).round().to_string();
        tr_with("export-minutes", &[("minutes", &minutes)])
    } else {
        // Every fifth second is exact enough and does not flicker.
        let seconds = ((seconds / 5.).ceil() * 5.).to_string();
        tr_with("export-seconds", &[("seconds", &seconds)])
    }
}

fn near(folder: &Path) -> String {
    let home = dirs::home_dir().unwrap_or_default();
    let short = folder.strip_prefix(home).unwrap_or(folder);
    short.display().to_string()
}

fn told(editor: &Editor) -> String {
    let edit = &editor.project.edit;
    let Some((item, ends)) = editor
        .selected
        .and_then(|item| Some((item, span(edit, item)?)))
    else {
        return tr("timeline");
    };
    let name = match item {
        Item::Clip(i) => tr_with("timeline-part", &[("number", &(i + 1).to_string())]),
        Item::Zoom(i) => format!("{} {}", tr("zoom-size"), times(edit.zooms[i].scale as f32)),
        Item::Text(i) => format!("{} “{}”", tr("text-new"), edit.texts[i].text),
        Item::Sign(i) => POINTS
            .iter()
            .find(|(kind, ..)| *kind == edit.signs[i].kind)
            .map_or_else(String::new, |(_, label, _)| tr(label)),
    };
    let [from, to] = ends.map(clock);
    tr_with(
        "timeline-chosen",
        &[("name", &name), ("from", &from), ("to", &to)],
    )
}

fn clock(seconds: f64) -> String {
    let tenths = (seconds.max(0.) * 10.).round() as u64;
    format!("{}:{:02}.{}", tenths / 600, tenths / 10 % 60, tenths % 10)
}
