//! The desktop app: projects and sessions on the left, the chosen session on the right.

mod changes;
mod colors;
mod field;
mod keys;
mod link;
mod terminal;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use futures::StreamExt;
use gpui::{
    AnyElement, App, Bounds, Context, Entity, Focusable, MouseButton, PathPromptOptions, Render, SharedString, Subscription, SystemNotification,
    Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb, size,
};
use rustro_core::agents::SHELL;
use rustro_core::proto::{Project, Reply, Request, SessionInfo, State, Status, Worktree};
use rustro_core::{Result, lock};

use changes::Changes;
use field::{Done, Field};
use link::Link;
use terminal::TerminalView;

struct Root {
    link: Arc<Link>,
    terminal: Entity<TerminalView>,
    changes: Entity<Changes>,
    showing_changes: bool,
    /// The project that gets a new worktree, and the field for its name.
    naming: Option<(String, Entity<Field>, Subscription)>,
    /// The worktree whose agents to choose from are shown.
    choosing: Option<String>,
    problem: Option<SharedString>,
    /// A worktree, and what its repository wants to run in it. Waits for the user.
    setup: Option<(String, String)>,
    /// What each session was doing when it was looked at last.
    known: HashMap<u32, Status>,
    window_active: bool,
    _activation: Subscription,
}

fn status_color(status: Status) -> u32 {
    match status {
        Status::Working => colors::WORKING,
        Status::Waiting => colors::WAITING,
        Status::Idle => colors::DONE,
        Status::Ended => colors::FAINT,
    }
}

fn status_text(status: Status) -> &'static str {
    match status {
        Status::Working => "çalışıyor",
        Status::Waiting => "seni bekliyor",
        Status::Idle => "hazır",
        Status::Ended => "bitti",
    }
}

fn session_name(s: &SessionInfo) -> String {
    let title = s.title.trim_start_matches(|c: char| !c.is_alphanumeric() && !matches!(c, '~' | '/')).trim();
    [s.name.as_str(), title, s.agent.as_str()].into_iter().find(|n| !n.is_empty()).unwrap_or_default().to_owned()
}

/// What is worth a notification when a session goes from one state to another.
fn news(before: Status, now: Status) -> Option<&'static str> {
    match (before, now) {
        (Status::Waiting, Status::Waiting) => None,
        (_, Status::Waiting) => Some("Seni bekliyor"),
        (Status::Working, Status::Idle) => Some("İşini bitirdi"),
        _ => None,
    }
}

fn notification_tag(session: u32) -> String {
    format!("session-{session}")
}

impl Root {
    /// Tells of agents that need the user, except for the session that is being looked at.
    fn tell_news(&mut self, cx: &mut Context<Self>) {
        let sessions = lock(&self.link.state).sessions.clone();
        let looked_at = self.terminal.read(cx).session.filter(|_| self.window_active);
        self.known.retain(|id, _| sessions.iter().any(|s| s.id == *id));
        for s in sessions.iter().filter(|s| s.agent != SHELL) {
            let before = self.known.insert(s.id, s.status);
            if let Some(body) = before.and_then(|b| news(b, s.status))
                && looked_at != Some(s.id)
            {
                cx.show_system_notification(SystemNotification {
                    tag: notification_tag(s.id).into(),
                    title: session_name(s).into(),
                    body: body.into(),
                    actions: vec![],
                });
            }
        }
    }

    fn new(link: Arc<Link>, mut woken: futures::channel::mpsc::UnboundedReceiver<()>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let terminal = cx.new(|cx| TerminalView::new(link.clone(), window, cx));
        cx.spawn(async move |this, cx| {
            while woken.next().await.is_some() {
                let shown = this.update(cx, |this, cx| {
                    this.link.looked();
                    this.tell_news(cx);
                    this.terminal.update(cx, |_, cx| cx.notify());
                    cx.notify();
                });
                if shown.is_err() {
                    break;
                }
            }
        })
        .detach();
        let first = lock(&link.state).sessions.iter().rev().find(|s| s.status != Status::Ended).map(|s| s.id);
        terminal.update(cx, |t, _| t.session = first);
        terminal.focus_handle(cx).focus(window, cx);
        let changes = cx.new(|cx| Changes::new(link.clone(), cx));
        let known = lock(&link.state).sessions.iter().map(|s| (s.id, s.status)).collect();
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            this.window_active = window.is_window_active();
            if let Some(id) = this.terminal.read(cx).session.filter(|_| this.window_active) {
                cx.dismiss_system_notification(&notification_tag(id)).detach();
            }
        });
        let root = cx.weak_entity();
        let handle = window.window_handle();
        cx.on_system_notification_response(move |response, cx| {
            let Some(id) = response.tag.strip_prefix("session-").and_then(|id| id.parse().ok()) else { return };
            let _ = handle.update(cx, |_, window, cx| {
                let _ = root.update(cx, |this, cx| this.choose(Some(id), window, cx));
                window.activate_window();
            });
            cx.activate(true);
        });
        Root {
            known,
            window_active: window.is_window_active(),
            _activation: activation,
            changes,
            showing_changes: false,
            link,
            terminal,
            naming: None,
            choosing: None,
            problem: None,
            setup: None,
        }
    }

    fn choose(&mut self, session: Option<u32>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = session {
            cx.dismiss_system_notification(&notification_tag(id)).detach();
        }
        self.terminal.update(cx, |t, cx| {
            t.session = session;
            cx.notify();
        });
        self.terminal.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Asks the server without holding the window up.
    fn ask(
        &mut self,
        request: Request,
        then: impl FnOnce(&mut Self, Reply, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.problem = None;
        let client = self.link.client.clone();
        let reply = cx.background_executor().spawn(async move { client.call(request) });
        cx.spawn_in(window, async move |this, cx| {
            let reply: Result<Reply> = reply.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match reply {
                    Ok(reply) => then(this, reply, window, cx),
                    Err(e) => this.problem = Some(e.0.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start(&mut self, cwd: String, agent: String, window: &mut Window, cx: &mut Context<Self>) {
        self.choosing = None;
        self.ask(
            Request::Start { cwd, agent, prompt: None, cols: 120, rows: 40 },
            |this, reply, window, cx| {
                if let Reply::Session(s) = reply {
                    this.choose(Some(s.id), window, cx);
                }
            },
            window,
            cx,
        );
    }

    /// Shows what the repository wants to run in a worktree. `asked`: also when it was approved before.
    fn look_for_setup(&mut self, path: String, asked: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.ask(
            Request::Setup { path: path.clone() },
            move |this, reply, _, _| match reply {
                Reply::Setup(Some(s)) if asked || !s.approved => this.setup = Some((path, s.text)),
                Reply::Setup(None) if asked => this.problem = Some("Bu depoda .rustro/setup dosyası yok.".into()),
                _ => {}
            },
            window,
            cx,
        );
    }

    fn setup_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (_, text) = self.setup.as_ref()?;
        Some(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .gap_2()
                .p_3()
                .bg(rgb(colors::SIDE))
                .border_b_1()
                .border_color(rgb(colors::LINE))
                .child("Bu depo yeni işlerde şunları çalıştırmak istiyor. Dosya değişmediği sürece bir daha sorulmaz.")
                .child(
                    div()
                        .id("setup text")
                        .max_h(px(220.))
                        .overflow_y_scroll()
                        .p_2()
                        .rounded_md()
                        .bg(rgb(colors::BACK))
                        .font_family(terminal::FAMILY)
                        .text_xs()
                        // An empty line keeps its height.
                        .children(text.lines().map(|l| div().min_h(px(16.)).child(l.replace('\t', "    ")))),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(Self::button("run setup", "onayla ve çalıştır").bg(rgb(colors::RAISED)).text_color(rgb(colors::ACCENT)).on_click(
                            cx.listener(|this, _, window, cx| {
                                let Some((path, text)) = this.setup.take() else { return };
                                this.ask(
                                    Request::RunSetup { path, text, cols: 120, rows: 40 },
                                    |this, reply, window, cx| {
                                        if let Reply::Session(s) = reply {
                                            this.choose(Some(s.id), window, cx);
                                        }
                                    },
                                    window,
                                    cx,
                                );
                            }),
                        ))
                        .child(Self::button("skip setup", "çalıştırma").on_click(cx.listener(|this, _, _, cx| {
                            this.setup = None;
                            cx.notify();
                        }))),
                )
                .into_any_element(),
        )
    }

    fn add_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some("Projeyi ekle".into()) });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else { return };
            let Some(path) = paths.first().map(|p| p.to_string_lossy().into_owned()) else { return };
            let _ = this.update_in(cx, |this, window, cx| this.ask(Request::AddProject { path }, |_, _, _, _| {}, window, cx));
        })
        .detach();
    }

    fn name_worktree(&mut self, project: String, window: &mut Window, cx: &mut Context<Self>) {
        let field = cx.new(|cx| Field::new("işin adı, sonra Enter", cx));
        field.focus_handle(cx).focus(window, cx);
        let id = project.clone();
        let done = cx.subscribe_in(&field, window, move |this, _, done: &Done, window, cx| {
            this.naming = None;
            match done {
                Done::Entered(name) if !name.is_empty() => {
                    let request = Request::CreateWorktree { project: id.clone(), name: name.clone(), base: None };
                    this.ask(
                        request,
                        |this, reply, window, cx| {
                            if let Reply::Worktree(w) = reply {
                                this.choosing = Some(w.path.clone());
                                this.look_for_setup(w.path, false, window, cx);
                            }
                        },
                        window,
                        cx,
                    );
                }
                _ => {}
            }
            this.terminal.focus_handle(cx).focus(window, cx);
            cx.notify();
        });
        self.naming = Some((project, field, done));
        cx.notify();
    }

    pub fn button(id: impl Into<SharedString>, text: impl Into<SharedString>) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id.into())
            .flex_none()
            .px_2()
            .py(px(2.))
            .rounded_sm()
            .cursor_pointer()
            .text_xs()
            .text_color(rgb(colors::FAINT))
            .hover(|s| s.bg(rgb(colors::RAISED)).text_color(rgb(colors::TEXT)))
            .child(text.into())
    }

    fn session_row(&self, s: &SessionInfo, chosen: bool, cx: &mut Context<Self>) -> AnyElement {
        let id = s.id;
        div()
            .id(("session", id as usize))
            .flex()
            .items_center()
            .gap_2()
            .ml_4()
            .px_2()
            .py_1()
            .rounded_md()
            .cursor_pointer()
            .when(chosen, |d| d.bg(rgb(colors::RAISED)))
            .hover(|d| d.bg(rgb(colors::RAISED)))
            .on_click(cx.listener(move |this, _, window, cx| this.choose(Some(id), window, cx)))
            .child(div().flex_none().size(px(7.)).rounded_full().bg(rgb(status_color(s.status))))
            .child(div().flex_1().min_w_0().truncate().child(session_name(s)))
            .child(div().flex_none().text_xs().text_color(rgb(colors::FAINT)).child(status_text(s.status)))
            .into_any_element()
    }

    fn worktree(&self, w: &Worktree, state: &State, cx: &mut Context<Self>) -> AnyElement {
        let chosen = self.terminal.read(cx).session;
        let path = w.path.clone();
        let open = self.choosing.as_ref() == Some(&w.path);
        let mut out = div().flex().flex_col().gap(px(1.)).child(
            div()
                .flex()
                .items_center()
                .px_2()
                .h(px(26.))
                .child(
                    div().flex_1().min_w_0().truncate().text_color(rgb(colors::FAINT)).child(w.branch.clone().unwrap_or_else(|| "(dal yok)".into())),
                )
                .child(Self::button(format!("new {}", w.path), if open { "vazgeç" } else { "+ ajan" }).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.choosing = if this.choosing.as_ref() == Some(&path) { None } else { Some(path.clone()) };
                        cx.notify();
                    },
                ))),
        );
        if open {
            out = out.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .ml_4()
                    .children(state.agents.iter().map(|agent| {
                        let (cwd, name) = (w.path.clone(), agent.clone());
                        Self::button(format!("start {agent} {}", w.path), agent.clone())
                            .bg(rgb(colors::RAISED))
                            .on_click(cx.listener(move |this, _, window, cx| this.start(cwd.clone(), name.clone(), window, cx)))
                    }))
                    .child({
                        let path = w.path.clone();
                        Self::button(format!("setup {path}"), "kurulum")
                            .on_click(cx.listener(move |this, _, window, cx| this.look_for_setup(path.clone(), true, window, cx)))
                    }),
            );
        }
        out.children(state.sessions.iter().filter(|s| s.cwd == w.path).map(|s| self.session_row(s, chosen == Some(s.id), cx))).into_any_element()
    }

    fn project(&self, p: &Project, state: &State, cx: &mut Context<Self>) -> AnyElement {
        let id = p.id.clone();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .mb_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .px_2()
                    .child(div().flex_1().min_w_0().truncate().font_weight(gpui::FontWeight::SEMIBOLD).child(p.name.clone()))
                    .child(
                        Self::button(format!("worktree {}", p.id), "+ yeni iş")
                            .on_click(cx.listener(move |this, _, window, cx| this.name_worktree(id.clone(), window, cx))),
                    ),
            )
            .children(self.naming.as_ref().filter(|(of, ..)| *of == p.id).map(|(_, field, _)| div().px_2().child(field.clone())))
            .children(p.worktrees.iter().map(|w| self.worktree(w, state, cx)))
            .into_any_element()
    }

    fn top_bar(&self, s: Option<&SessionInfo>, cx: &mut Context<Self>) -> AnyElement {
        let bar = div().flex().flex_none().items_center().gap_2().h(px(40.)).px_3().border_b_1().border_color(rgb(colors::LINE));
        let Some(s) = s else { return bar.into_any_element() };
        let (id, ended) = (s.id, s.status == Status::Ended);
        bar.child(div().flex_none().size(px(8.)).rounded_full().bg(rgb(status_color(s.status))))
            .child(div().flex_1().min_w_0().truncate().child(session_name(s)))
            .child(div().flex_none().text_xs().text_color(rgb(colors::FAINT)).child(match s.exit_code {
                Some(code) => format!("bitti, kod {code}"),
                None => status_text(s.status).into(),
            }))
            .child(Self::button("changes", "değişiklikler").when(self.showing_changes, |b| b.bg(rgb(colors::RAISED))).on_click(cx.listener(
                |this, _, _, cx| {
                    this.showing_changes = !this.showing_changes;
                    cx.notify();
                },
            )))
            .child(Self::button("copy", "ekranı kopyala").on_click(cx.listener(|this, _, _, cx| this.terminal.read(cx).copy_screen(cx))))
            .when(ended && s.can_continue, |d| {
                d.child(Self::button("continue", "devam et").text_color(rgb(colors::ACCENT)).on_click(cx.listener(move |this, _, window, cx| {
                    let request = Request::Continue { session: id, cols: 120, rows: 40 };
                    this.ask(
                        request,
                        |this, reply, window, cx| {
                            if let Reply::Session(s) = reply {
                                this.choose(Some(s.id), window, cx);
                            }
                        },
                        window,
                        cx,
                    );
                })))
            })
            .child(Self::button("stop", if ended { "kaldır" } else { "durdur" }).on_click(cx.listener(move |this, _, window, cx| {
                if ended {
                    this.ask(Request::Close { session: id }, |this, _, window, cx| this.choose(None, window, cx), window, cx);
                } else {
                    this.ask(Request::Stop { session: id }, |_, _, _, _| {}, window, cx);
                }
            })))
            .into_any_element()
    }
}

impl Render for Root {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = lock(&self.link.state).clone();
        let chosen = self.terminal.read(cx).session.and_then(|id| state.sessions.iter().find(|s| s.id == id));
        // Only looked at while it is on the screen.
        let watched = chosen.filter(|_| self.showing_changes).map(|s| s.cwd.clone());
        let shows_changes = watched.is_some();
        self.changes.update(cx, |c, cx| c.show(watched, cx));
        let problem = if self.link.lost.load(Ordering::Acquire) {
            Some("Sunucuyla bağlantı koptu. Uygulamayı yeniden aç.".into())
        } else {
            self.problem.clone()
        };
        div()
            .size_full()
            .flex()
            .bg(rgb(colors::BACK))
            .text_color(rgb(colors::TEXT))
            .text_sm()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w(px(280.))
                    .h_full()
                    .bg(rgb(colors::SIDE))
                    .border_r_1()
                    .border_color(rgb(colors::LINE))
                    // Room for the window's own buttons.
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_end()
                            .h(px(40.))
                            .px_2()
                            .child(Self::button("add", "+ proje").on_click(cx.listener(|this, _, window, cx| this.add_project(window, cx)))),
                    )
                    .child(
                        div()
                            .id("projects")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .p_2()
                            .when(state.projects.is_empty(), |d| {
                                d.child(div().p_2().text_color(rgb(colors::FAINT)).child("Başlamak için bir git projesi ekle."))
                            })
                            .children(state.projects.iter().map(|p| self.project(p, &state, cx))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(self.top_bar(chosen, cx))
                    .children(problem.map(|text| {
                        div().id("problem").flex_none().px_3().py_2().bg(rgb(0x3a1f26)).cursor_pointer().child(text).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.problem = None;
                                cx.notify();
                            }),
                        )
                    }))
                    .children(self.setup_panel(cx))
                    .child(if chosen.is_some() {
                        div().flex_1().min_h_0().child(self.terminal.clone())
                    } else {
                        div()
                            .flex_1()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(rgb(colors::FAINT))
                            .child("Soldan bir oturum seç ya da yeni bir ajan başlat.")
                    }),
            )
            .when(shows_changes, |d| {
                d.child(div().flex_none().w(px(440.)).h_full().border_l_1().border_color(rgb(colors::LINE)).child(self.changes.clone()))
            })
    }
}

fn main() {
    let (link, woken) = match Link::open() {
        Ok(open) => open,
        Err(e) => {
            eprintln!("rustro: {e}");
            std::process::exit(1);
        }
    };
    gpui_platform::application().run(move |cx: &mut App| {
        cx.set_app_identity("io.github.ae52.rustro", "Rustro");
        let bounds = Bounds::centered(None, size(px(1180.), px(760.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("Rustro".into()),
                appears_transparent: true,
                traffic_light_position: Some(gpui::point(px(13.), px(13.))),
            }),
            window_min_size: Some(size(px(640.), px(400.))),
            ..Default::default()
        };
        // The sessions go on in the server.
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit()
            }
        })
        .detach();
        let opened = cx.open_window(options, |window, cx| cx.new(|cx| Root::new(link, woken, window, cx)));
        cx.spawn(async move |cx| {
            if let Err(e) = opened.await {
                eprintln!("rustro: the window cannot be opened: {e}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.activate(true);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_needs_the_user_is_news() {
        assert!(news(Status::Working, Status::Waiting).is_some() && news(Status::Idle, Status::Waiting).is_some());
        assert!(news(Status::Working, Status::Idle).is_some());
        for (before, now) in
            [(Status::Waiting, Status::Waiting), (Status::Waiting, Status::Idle), (Status::Idle, Status::Working), (Status::Working, Status::Ended)]
        {
            assert_eq!(news(before, now), None);
        }
    }
}
