//! First-run native GPUI onboarding screen: asks the user to choose a local
//! folder for Rocket's SQLite databases and pick their retrieval memory footprint
//! before opening the main terminal workspace.

use crate::hc::Core;
use crate::mods::Request;
use crate::settings::{self, color as c};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use rocket_storage::{
    BootstrapConfig, DataDirSource, RetrievalMode, SystemPaths, check_writable, default_data_dir,
    detect_existing_db, resolve_data_dir, write_bootstrap,
};
use std::path::PathBuf;
use std::sync::Arc;

const ICON: &[u8] = include_bytes!("../assets/icons/herdr-ui-icon-clean.png");

enum State {
    Ready,
    Busy(&'static str),
    Failed(String),
}

pub struct RocketOnboarding {
    core: Option<Arc<Core>>,
    requests: Option<async_channel::Receiver<Request>>,
    icon: Arc<Image>,
    selected_dir: PathBuf,
    default_dir: PathBuf,
    existing_db: bool,
    retrieval_mode: RetrievalMode,
    state: State,
}

pub fn open(core: Arc<Core>, requests: async_channel::Receiver<Request>, cx: &mut App) {
    let sys = SystemPaths::from_env();
    let res = resolve_data_dir();
    let default_dir = default_data_dir(&sys);
    let selected_dir = res.dir;
    let existing_db = detect_existing_db(&selected_dir);

    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(640.0), px(540.0)),
            cx,
        ))),
        titlebar: Some(TitlebarOptions {
            title: Some("Rocket ADE — Setup".into()),
            ..Default::default()
        }),
        app_id: Some("rocket-ade".into()),
        ..Default::default()
    };
    let icon = Arc::new(Image::from_bytes(ImageFormat::Png, ICON.to_vec()));
    cx.open_window(options, |_, cx| {
        cx.new(|_| RocketOnboarding {
            core: Some(core),
            requests: Some(requests),
            icon,
            selected_dir,
            default_dir,
            existing_db,
            retrieval_mode: res.retrieval_mode,
            state: State::Ready,
        })
    })
    .expect("cannot open the Rocket ADE onboarding window");
    cx.activate(true);
}

impl RocketOnboarding {
    fn choose_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.state, State::Busy(_)) {
            return;
        }
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose Rocket data folder".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let picked = paths.await;
            let _ = this.update_in(cx, |this, _window, cx| {
                if let Ok(Ok(Some(list))) = picked {
                    if let Some(dir) = list.into_iter().next() {
                        this.existing_db = detect_existing_db(&dir);
                        this.selected_dir = dir;
                        this.state = State::Ready;
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn reset_default(&mut self, cx: &mut Context<Self>) {
        if matches!(self.state, State::Busy(_)) {
            return;
        }
        self.selected_dir = self.default_dir.clone();
        self.existing_db = detect_existing_db(&self.selected_dir);
        self.state = State::Ready;
        cx.notify();
    }

    fn set_mode(&mut self, mode: RetrievalMode, cx: &mut Context<Self>) {
        if matches!(self.state, State::Busy(_)) {
            return;
        }
        self.retrieval_mode = mode;
        cx.notify();
    }

    fn finish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.state, State::Busy(_)) {
            return;
        }
        let dir = self.selected_dir.clone();
        let mode = self.retrieval_mode;
        self.state = State::Busy("Initializing local SQLite database…");
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let verified = check_writable(&dir)?;
                    let sys = SystemPaths::from_env();
                    write_bootstrap(
                        &sys,
                        &BootstrapConfig {
                            data_dir: Some(verified.to_string_lossy().into_owned()),
                            setup_done: true,
                            retrieval_mode: mode,
                        },
                    )?;
                    crate::rocket_host::init_with(verified, DataDirSource::Bootstrap, mode)
                        .map_err(|e| format!("Database setup failed: {e}"))?;
                    Ok::<(), String>(())
                })
                .await;

            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(()) => {
                    let (Some(core), Some(requests)) = (this.core.take(), this.requests.take()) else {
                        return;
                    };
                    window.remove_window();
                    crate::open_main(core, requests, cx);
                }
                Err(err) => {
                    this.state = State::Failed(err);
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

fn button(id: &'static str, label: &'static str, primary: bool) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(36.0))
        .px(px(16.0))
        .flex()
        .items_center()
        .rounded(px(8.0))
        .cursor_pointer()
        .text_size(px(13.5))
        .font_weight(FontWeight::SEMIBOLD)
        .when(primary, |d| {
            d.bg(c("accent"))
                .text_color(c("accent_foreground"))
                .hover(|s| s.opacity(0.9))
        })
        .when(!primary, |d| {
            d.border_1()
                .border_color(c("border"))
                .text_color(c("foreground"))
                .hover(|s| s.bg(c("raised")))
        })
        .child(label)
}

fn mode_card(
    id: &'static str,
    title: &'static str,
    subtitle: &'static str,
    selected: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .p(px(10.0))
        .rounded(px(8.0))
        .border_1()
        .cursor_pointer()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .when(selected, |d| d.border_color(c("accent")).bg(c("raised")))
        .when(!selected, |d| {
            d.border_color(c("border")).hover(|s| s.bg(c("raised")))
        })
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c("foreground"))
                .child(title),
        )
        .child(
            div()
                .text_size(px(12.0))
                .text_color(c("muted"))
                .child(subtitle),
        )
}

impl Render for RocketOnboarding {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = matches!(self.state, State::Busy(_));
        let path_text = self.selected_dir.to_string_lossy().into_owned();
        let is_default = self.selected_dir == self.default_dir;

        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(c("background"))
            .text_color(c("foreground"))
            .font_family(settings::get().ui_font_family.clone())
            .child(
                div()
                    .w(px(540.0))
                    .flex()
                    .flex_col()
                    .gap(px(16.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(14.0))
                            .child(img(self.icon.clone()).w(px(44.0)).h(px(44.0)).flex_shrink_0())
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(21.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Choose your Rocket ADE data folder"),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(13.5))
                            .line_height(px(20.0))
                            .text_color(c("muted"))
                            .child("Rocket stores its local SQLite databases, encryption key, and optional models in this folder. Your choice is remembered across updates and keeps terminal memory lightweight."),
                    )
                    .child(
                        div()
                            .p(px(12.0))
                            .rounded(px(8.0))
                            .border_1()
                            .border_color(c("border"))
                            .bg(c("raised"))
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(c("dim"))
                                    .child("DATA DIRECTORY"),
                            )
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(c("foreground"))
                                    .child(path_text),
                            )
                            .when(self.existing_db, |d| {
                                d.child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(c("accent"))
                                        .child("Existing rocket-rag.db found here — it will be reused in place."),
                                )
                            })
                            .child(
                                div()
                                    .flex()
                                    .gap(px(8.0))
                                    .pt(px(2.0))
                                    .child(
                                        button("pick-dir", "Choose folder…", false).when(!busy, |d| {
                                            d.on_click(cx.listener(|this, _, w, cx| {
                                                this.choose_folder(w, cx)
                                            }))
                                        }),
                                    )
                                    .when(!is_default, |d| {
                                        d.child(button("reset-dir", "Use default", false).when(
                                            !busy,
                                            |b| {
                                                b.on_click(cx.listener(|this, _, _, cx| {
                                                    this.reset_default(cx)
                                                }))
                                            },
                                        ))
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(c("dim"))
                                    .child("RETRIEVAL MEMORY FOOTPRINT"),
                            )
                            .child(
                                mode_card(
                                    "mode-fts",
                                    "Ultra-light — FTS5 + Linked Notes (Recommended)",
                                    "0 MB ML RAM · Instant keyword search & 2-hop neighbor links.",
                                    self.retrieval_mode == RetrievalMode::FtsOnly,
                                )
                                .when(!busy, |d| {
                                    d.on_click(cx.listener(|this, _, _, cx| {
                                        this.set_mode(RetrievalMode::FtsOnly, cx)
                                    }))
                                }),
                            )
                            .child(
                                mode_card(
                                    "mode-light",
                                    "Hybrid Light — FTS5 + MiniLM (384-d on-demand)",
                                    "0 MB idle · Spawns an ephemeral worker only when indexing/searching.",
                                    self.retrieval_mode == RetrievalMode::HybridLight,
                                )
                                .when(!busy, |d| {
                                    d.on_click(cx.listener(|this, _, _, cx| {
                                        this.set_mode(RetrievalMode::HybridLight, cx)
                                    }))
                                }),
                            )
                            .child(
                                mode_card(
                                    "mode-accurate",
                                    "Hybrid Accurate — FTS5 + nomic (768-d on-demand)",
                                    "0 MB idle · Highest semantic recall, larger temporary burst when active.",
                                    self.retrieval_mode == RetrievalMode::HybridAccurate,
                                )
                                .when(!busy, |d| {
                                    d.on_click(cx.listener(|this, _, _, cx| {
                                        this.set_mode(RetrievalMode::HybridAccurate, cx)
                                    }))
                                }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .pt(px(4.0))
                            .child(match &self.state {
                                State::Ready => div()
                                    .text_size(px(12.0))
                                    .text_color(c("dim"))
                                    .child("You can change this later in Settings."),
                                State::Busy(what) => div()
                                    .text_size(px(12.5))
                                    .text_color(c("accent"))
                                    .child(*what),
                                State::Failed(e) => div()
                                    .text_size(px(12.5))
                                    .text_color(c("blocked"))
                                    .child(e.clone()),
                            })
                            .child(button("continue", "Continue", true).when(!busy, |d| {
                                d.on_click(cx.listener(|this, _, w, cx| this.finish(w, cx)))
                            })),
                    ),
            )
    }
}
