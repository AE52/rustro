//! What has changed in a worktree since the last commit: the files, and the lines of one of them.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use gpui::{Context, Entity, Render, SharedString, Subscription, Task, Window, div, prelude::*, px, rgb, uniform_list};
use rustro_core::Result;
use rustro_core::proto::{Change, Reply, Request};

use crate::field::{Done, Field};
use crate::link::Link;
use crate::{Root, colors};

/// How often the files are looked at while they are shown.
const AGAIN: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Added,
    Removed,
    Place,
    Same,
}

#[derive(Clone)]
struct DiffLine {
    kind: Kind,
    /// Its number in the new file, or in the old one when it was removed.
    number: Option<usize>,
    text: SharedString,
}

/// The lines of a diff of one file, without git's lines at the top.
fn lines(diff: &str) -> Vec<DiffLine> {
    let mut out = vec![];
    let (mut old, mut new, mut inside) = (0, 0, false);
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("@@ ") {
            let start = |sign: char| rest.split(' ').find_map(|p| p.strip_prefix(sign)?.split(',').next()?.parse().ok()).unwrap_or(0);
            (old, new, inside) = (start('-'), start('+'), true);
            out.push(DiffLine { kind: Kind::Place, number: None, text: line.to_owned().into() });
            continue;
        }
        if !inside {
            if line.starts_with("Binary files") {
                out.push(DiffLine { kind: Kind::Place, number: None, text: "İkili dosya".into() });
            }
            continue;
        }
        let kind = match line.as_bytes().first() {
            Some(b'+') => Kind::Added,
            Some(b'-') => Kind::Removed,
            // "\ No newline at end of file"
            Some(b'\\') => continue,
            _ => Kind::Same,
        };
        let count = if kind == Kind::Removed { &mut old } else { &mut new };
        let number = Some(*count);
        *count += 1;
        if kind == Kind::Same {
            old += 1;
        }
        let text = line.get(1..).unwrap_or_default().replace('\t', "    ");
        out.push(DiffLine { kind, number, text: text.into() });
    }
    out
}

pub struct Changes {
    link: Arc<Link>,
    path: Option<String>,
    files: Vec<Change>,
    file: Option<String>,
    diff: Arc<Vec<DiffLine>>,
    problem: Option<SharedString>,
    /// Looks again and again; ends when it is dropped.
    watching: Option<Task<()>>,
    /// The files that the next commit leaves out.
    left_out: HashSet<String>,
    message: Entity<Field>,
    _entered: Subscription,
    busy: bool,
    /// How the last thing that was asked for went, and whether it went well.
    told: Option<(bool, SharedString)>,
}

impl Changes {
    pub fn new(link: Arc<Link>, cx: &mut Context<Self>) -> Self {
        let message = cx.new(|cx| Field::new("commit mesajı", cx));
        let entered = cx.subscribe(&message, |this, _, done: &Done, cx| {
            if let Done::Entered(_) = done {
                this.commit(cx);
            }
        });
        Changes {
            link,
            path: None,
            files: vec![],
            file: None,
            diff: Arc::default(),
            problem: None,
            watching: None,
            left_out: HashSet::new(),
            message,
            _entered: entered,
            busy: false,
            told: None,
        }
    }

    fn commit(&mut self, cx: &mut Context<Self>) {
        let message = self.message.read(cx).text().to_owned();
        let files: Vec<_> = self.files.iter().map(|f| f.path.clone()).filter(|f| !self.left_out.contains(f)).collect();
        let Some(path) = self.path.clone() else { return };
        if message.is_empty() || files.is_empty() {
            self.told = Some((false, if files.is_empty() { "Hiç dosya seçili değil" } else { "Önce mesajı yaz" }.into()));
            return cx.notify();
        }
        self.run(vec![Request::Commit { path, files, message }], "Commit yapıldı", cx);
    }

    fn push(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self.path.clone() {
            self.run(vec![Request::Push { path }], "Gönderildi", cx);
        }
    }

    fn pull_request(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self.path.clone() {
            let open = Request::PullRequest { path: path.clone(), title: String::new(), body: String::new() };
            self.run(vec![Request::Push { path }, open], "PR açıldı", cx);
        }
    }

    /// One thing after the other, until one goes wrong.
    fn run(&mut self, requests: Vec<Request>, done: &'static str, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        (self.busy, self.told) = (true, None);
        let (link, path, commits) = (self.link.clone(), self.path.clone(), matches!(requests[..], [Request::Commit { .. }]));
        let answer =
            cx.background_executor().spawn(async move { requests.into_iter().try_fold(Reply::Done, |_, request| link.client.call(request)) });
        cx.spawn(async move |this, cx| {
            let answer: Result<Reply> = answer.await;
            let _ = this.update(cx, |this, cx| {
                // Another worktree may be shown by now.
                if this.path != path {
                    return;
                }
                this.busy = false;
                this.told = Some(match &answer {
                    Ok(_) => (true, done.into()),
                    Err(e) => (false, e.0.clone().into()),
                });
                if commits && answer.is_ok() {
                    this.message.update(cx, |m, cx| m.clear(cx));
                    this.watch(cx);
                }
                if let Ok(Reply::Text(address)) = answer {
                    cx.open_url(&address);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Shows a worktree and keeps up with it; None: rests.
    pub fn show(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        if self.path == path {
            return;
        }
        *self = Changes { path, ..Changes::new(self.link.clone(), cx) };
        if self.path.is_some() {
            self.watch(cx);
        }
        cx.notify();
    }

    fn choose(&mut self, file: String, cx: &mut Context<Self>) {
        self.file = if self.file.as_ref() == Some(&file) { None } else { Some(file) };
        self.diff = Arc::default();
        self.watch(cx);
        cx.notify();
    }

    fn watch(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else { return };
        let (link, file) = (self.link.clone(), self.file.clone());
        self.watching = Some(cx.spawn(async move |this, cx| {
            loop {
                let (link, path, file) = (link.clone(), path.clone(), file.clone());
                let found = cx.background_executor().spawn(async move { look(&link, path, file) }).await;
                let shown = this.update(cx, |this, cx| {
                    match found {
                        Ok((files, diff)) => {
                            this.files = files;
                            this.diff = Arc::new(diff);
                            this.problem = None;
                        }
                        Err(e) => this.problem = Some(e.0.into()),
                    }
                    cx.notify();
                });
                if shown.is_err() {
                    break;
                }
                cx.background_executor().timer(AGAIN).await;
            }
        }));
    }
}

fn look(link: &Link, path: String, file: Option<String>) -> Result<(Vec<Change>, Vec<DiffLine>)> {
    let Reply::Changes(files) = link.client.call(Request::Changes { path: path.clone() })? else { return Ok(Default::default()) };
    // A file that is as it was has no diff any more.
    let diff = match file.filter(|f| files.iter().any(|c| c.path == *f)) {
        Some(file) => match link.client.call(Request::Diff { path, file })? {
            Reply::Text(text) => lines(&text),
            _ => vec![],
        },
        None => vec![],
    };
    Ok((files, diff))
}

fn state(change: &Change) -> (&'static str, u32) {
    match change.state.as_str() {
        "??" => ("yeni", colors::DONE),
        s if s.contains('U') || s == "AA" || s == "DD" => ("çakışma", colors::WAITING),
        s if s.contains('D') => ("silindi", colors::WAITING),
        s if s.contains('A') => ("yeni", colors::DONE),
        s if s.contains('R') => ("taşındı", colors::ACCENT),
        _ => ("değişti", colors::WORKING),
    }
}

fn row(line: &DiffLine) -> impl IntoElement + use<> {
    let (sign, color, back) = match line.kind {
        Kind::Added => ("+", colors::DONE, Some(0x15251f)),
        Kind::Removed => ("-", colors::WAITING, Some(0x2a191f)),
        Kind::Place => ("", colors::ACCENT, Some(colors::RAISED)),
        Kind::Same => ("", colors::TEXT, None),
    };
    div()
        .flex()
        .h(px(18.))
        .w_full()
        .when_some(back, |d, back| d.bg(rgb(back)))
        .child(div().flex_none().w(px(44.)).pr_2().text_right().text_color(rgb(colors::FAINT)).children(line.number.map(|n| n.to_string())))
        .child(div().flex_none().w(px(14.)).text_color(rgb(color)).child(sign))
        .child(div().flex_none().whitespace_nowrap().text_color(rgb(color)).child(line.text.clone()))
}

impl Render for Changes {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let me: Entity<Self> = cx.entity();
        let diff = self.diff.clone();
        let files = self.files.iter().enumerate().map(|(i, change)| {
            let (text, color) = state(change);
            let (file, me) = (change.path.clone(), me.clone());
            let (of_mark, mark) = (me.clone(), change.path.clone());
            let taken = !self.left_out.contains(&change.path);
            div()
                .id(("file", i))
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .h(px(26.))
                .rounded_md()
                .cursor_pointer()
                .when(self.file.as_ref() == Some(&change.path), |d| d.bg(rgb(colors::RAISED)))
                .hover(|d| d.bg(rgb(colors::RAISED)))
                .on_click(move |_, _, cx| me.update(cx, |this, cx| this.choose(file.clone(), cx)))
                .child(
                    div()
                        .id(("take", i))
                        .flex_none()
                        .size(px(14.))
                        .rounded_sm()
                        .border_1()
                        .border_color(rgb(if taken { colors::ACCENT } else { colors::FAINT }))
                        .when(taken, |d| d.bg(rgb(colors::ACCENT)))
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            of_mark.update(cx, |this, cx| {
                                if !this.left_out.remove(&mark) {
                                    this.left_out.insert(mark.clone());
                                }
                                cx.notify();
                            });
                        }),
                )
                .child(div().flex_1().min_w_0().truncate().child(change.path.clone()))
                .child(div().flex_none().text_xs().text_color(rgb(color)).child(text))
        });
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(colors::SIDE))
            .child(div().flex_none().flex().items_center().h(px(40.)).px_3().border_b_1().border_color(rgb(colors::LINE)).child(
                match self.files.len() {
                    0 if self.problem.is_none() => "Değişiklik yok".to_owned(),
                    n => format!("{n} dosya değişti"),
                },
            ))
            .children(self.problem.clone().map(|p| div().flex_none().p_3().text_color(rgb(colors::WAITING)).child(p)))
            .when(!self.files.is_empty(), |d| d.child(div().id("files").flex_none().max_h(px(240.)).overflow_y_scroll().p_2().children(files)))
            .when(self.path.is_some(), |d| {
                let button = |id, text| Root::button(id, text).bg(rgb(colors::RAISED)).when(self.busy, |b| b.opacity(0.5));
                d.child(
                    div()
                        .flex_none()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p_2()
                        .border_t_1()
                        .border_color(rgb(colors::LINE))
                        .when(!self.files.is_empty(), |d| d.child(self.message.clone()))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .when(!self.files.is_empty(), |d| {
                                    d.child(button("commit", "commit").on_click(cx.listener(|this, _, _, cx| this.commit(cx))))
                                })
                                .child(button("push", "gönder").on_click(cx.listener(|this, _, _, cx| this.push(cx))))
                                .child(button("pull request", "PR aç").on_click(cx.listener(|this, _, _, cx| this.pull_request(cx))))
                                .when(self.busy, |d| d.child(div().text_xs().text_color(rgb(colors::FAINT)).child("çalışıyor…"))),
                        )
                        .children(
                            self.told
                                .clone()
                                .map(|(well, text)| div().text_xs().text_color(rgb(if well { colors::DONE } else { colors::WAITING })).child(text)),
                        ),
                )
            })
            .when(!diff.is_empty(), |d| {
                d.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .border_t_1()
                        .border_color(rgb(colors::LINE))
                        .font_family(crate::terminal::FAMILY)
                        .text_size(px(12.))
                        .child(uniform_list("diff", diff.len(), move |range, _, _| diff[range].iter().map(row).collect::<Vec<_>>()).size_full()),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_have_the_numbers_of_their_file() {
        let diff = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -3,3 +3,3 @@ fn main() {\n same\n-old\n+\tnew\n+--- not a header\n end\n\\ No newline at end of file\n@@ -20 +21 @@\n-a\n+b\n";
        let got: Vec<_> =
            lines(diff).into_iter().filter(|l| l.kind != Kind::Place).map(|l| (l.kind, l.number.unwrap(), l.text.to_string())).collect();
        let want = [
            (Kind::Same, 3, "same"),
            (Kind::Removed, 4, "old"),
            (Kind::Added, 4, "    new"),
            (Kind::Added, 5, "--- not a header"),
            (Kind::Same, 6, "end"),
            (Kind::Removed, 20, "a"),
            (Kind::Added, 21, "b"),
        ];
        assert_eq!(got, want.map(|(k, n, t)| (k, n, t.to_owned())));
    }
}
