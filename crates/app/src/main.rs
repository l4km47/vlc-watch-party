#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod settings;

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use gpui_kit::component::{ActiveTheme, Disableable, StyledExt, alert::Alert, button::*, input::*, tag::Tag};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use settings::Settings;
use tokio::runtime::Runtime;
use watchparty_core::invite::{Invite, parse_server};
use watchparty_core::protocol::Status;
use watchparty_core::session::{Connection, FileInfo, FileMatch, Person, PlayerStatus, Session, View, compare};

/// Networking and VLC run here, so they can never hold up the window.
static BACKGROUND: LazyLock<Runtime> = LazyLock::new(|| Runtime::new().expect("Windows could not start background threads"));

struct Party {
    session: Session,
    view: View,
    hosting: bool,
    invite: Invite,
    copied: bool,
    _updates: Task<()>,
}

struct App {
    name: Entity<InputState>,
    server: Entity<InputState>,
    link: Entity<InputState>,
    /// What is wrong with the start form, or why the last party ended.
    notice: Option<SharedString>,
    video: Option<PathBuf>,
    subtitle: Option<PathBuf>,
    party: Option<Party>,
}

#[derive(Clone, Copy)]
enum Pick {
    Video,
    Subtitle,
}

impl App {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let saved = Settings::load();
        let mut field = |hint: &'static str, value: String| {
            cx.new(|cx| InputState::new(window, cx).placeholder(hint).default_value(value))
        };
        Self {
            name: field("Shown to your friends", saved.name),
            server: field("party.example.com", saved.server),
            link: field("Paste the invite your host sent you", String::new()),
            notice: None,
            // A video dropped on the program's icon arrives as its first argument.
            video: std::env::args_os().nth(1).map(PathBuf::from).filter(|p| p.is_absolute() && p.is_file()),
            subtitle: None,
            party: None,
        }
    }

    fn begin(&mut self, hosting: bool, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_owned();
        let server = self.server.read(cx).value().trim().to_owned();
        let invite = if name.is_empty() {
            Err("Enter your name first.".to_owned())
        } else if hosting {
            parse_server(&server).map(|server| {
                let (invite, key) = Invite::new(server);
                (invite, Some(key))
            })
        } else {
            Invite::parse(&self.link.read(cx).value()).map(|invite| (invite, None))
        };
        let (invite, host_key) = match invite {
            Ok(both) => both,
            Err(problem) => {
                self.notice = Some(problem.into());
                return cx.notify();
            }
        };
        Settings { name: name.clone(), server }.save();

        let _background = BACKGROUND.enter();
        let session = Session::start(invite.clone(), host_key, &name);
        let mut updates = session.view.clone();
        let view = updates.borrow_and_update().clone();
        let task = cx.spawn(async move |this, cx| {
            while updates.changed().await.is_ok() {
                let view = updates.borrow_and_update().clone();
                if this.update(cx, |this, cx| this.refresh(view, cx)).is_err() {
                    return;
                }
            }
        });
        self.notice = None;
        self.party = Some(Party { session, view, hosting, invite, copied: false, _updates: task });
        cx.notify();
    }

    fn refresh(&mut self, view: View, cx: &mut Context<Self>) {
        if let Connection::Ended(reason) = &view.connection {
            self.notice = Some(reason.clone().into());
            self.party = None;
        } else if let Some(party) = &mut self.party {
            party.view = view;
        }
        cx.notify();
    }

    fn pick(&mut self, what: Pick, cx: &mut Context<Self>) {
        let answer = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: None });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = answer.await {
                let _ = this.update(cx, |this, cx| {
                    match what {
                        Pick::Video => {
                            this.video = paths.pop();
                            this.subtitle = None;
                        }
                        Pick::Subtitle => this.subtitle = paths.pop(),
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn start_page(&self, cx: &mut Context<Self>) -> Div {
        div()
            .v_flex()
            .gap_5()
            .child(heading("VLC Watch Party", "Watch together, each in your own VLC. Everyone needs their own copy of the video.", cx))
            .children(self.notice.clone().map(|text| Alert::error("notice", text)))
            .child(labelled("Your name", Input::new(&self.name)))
            .child(
                card(cx)
                    .child(labelled("Join a party", Input::new(&self.link)))
                    .child(Button::new("join").primary().label("Join").on_click(cx.listener(|this, _, _, cx| this.begin(false, cx)))),
            )
            .child(
                card(cx)
                    .child(labelled("Host a party", Input::new(&self.server)))
                    .child(muted("The address of your watch party server.", cx))
                    .child(Button::new("host").label("Create party").on_click(cx.listener(|this, _, _, cx| this.begin(true, cx)))),
            )
    }

    fn room_page(&self, party: &Party, cx: &mut Context<Self>) -> Div {
        let view = &party.view;
        let connected = view.connection == Connection::Connected;
        let (tag, text) = match view.connection {
            Connection::Connected => (Tag::success(), "Connected"),
            Connection::Connecting => (Tag::secondary(), "Connecting…"),
            _ => (Tag::warning(), "Reconnecting…"),
        };
        let host_file = view.people.iter().find(|p| p.host).and_then(|p| p.file.as_ref());

        div()
            .v_flex()
            .gap_5()
            .child(
                div()
                    .h_flex()
                    .justify_between()
                    .child(div().h_flex().gap_3().child(div().text_xl().font_semibold().child(if party.hosting { "Your party" } else { "Watch party" })).child(tag.child(text)))
                    .child(Button::new("leave").ghost().label(if party.hosting { "End party" } else { "Leave" }).on_click(cx.listener(|this, _, _, cx| {
                        this.party = None;
                        cx.notify();
                    }))),
            )
            .children(party.hosting.then(|| {
                card(cx)
                    .child(muted("Send this only to people you want in. Anyone who has it can join.", cx))
                    .child(Button::new("copy").primary().disabled(!connected).label(if party.copied { "Copied" } else { "Copy invite" }).on_click(cx.listener(
                        |this, _, _, cx| {
                            if let Some(party) = &mut this.party {
                                cx.write_to_clipboard(ClipboardItem::new_string(party.invite.link()));
                                party.copied = true;
                                cx.notify();
                            }
                        },
                    )))
            }))
            .child(self.video_card(party, cx))
            .child(
                div()
                    .v_flex()
                    .gap_2()
                    .child(div().font_semibold().child(format!("People ({})", view.people.len())))
                    .children(view.people.iter().map(|person| person_row(person, host_file, cx))),
            )
    }

    fn video_card(&self, party: &Party, cx: &mut Context<Self>) -> Div {
        let view = &party.view;
        let opening = view.player == PlayerStatus::Opening;
        let open = view.player == PlayerStatus::Open;
        let hint = match (open, party.hosting) {
            (false, _) => "Choose your copy of the video, then open it in VLC.",
            (true, true) => "Press play, pause or seek in VLC and everyone follows.",
            (true, false) if !view.following => "You are watching on your own. Rejoin to catch up with the host.",
            (true, false) if !view.people.iter().any(|p| p.host) => "The host is not here. VLC stays paused until they return.",
            (true, false) if view.host_playing => "VLC is following the host.",
            (true, false) => "Ready. VLC will start when the host presses play.",
        };
        card(cx)
            .children(view.problem.clone().map(|problem| Alert::error("problem", problem)))
            .child(file_row("video", "Video", self.video.as_deref(), "None chosen", cx.listener(|this, _, _, cx| this.pick(Pick::Video, cx)), cx))
            .child(file_row("subtitle", "Subtitles", self.subtitle.as_deref(), "Automatic", cx.listener(|this, _, _, cx| this.pick(Pick::Subtitle, cx)), cx))
            .child(muted(hint, cx))
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .child(
                        Button::new("open")
                            .map(|b| if open { b } else { b.primary() })
                            .label(if opening { "Opening VLC…" } else if open { "Open again" } else { "Open in VLC" })
                            .disabled(self.video.is_none() || opening)
                            .on_click(cx.listener(|this, _, _, _| {
                                if let (Some(party), Some(video)) = (&this.party, &this.video) {
                                    party.session.open(video.clone(), this.subtitle.clone());
                                }
                            })),
                    )
                    .children((open && !party.hosting).then(|| {
                        let following = view.following;
                        Button::new("follow").label(if following { "Stop following" } else { "Rejoin" }).on_click(cx.listener(move |this, _, _, _| {
                            if let Some(party) = &this.party {
                                party.session.follow(!following);
                            }
                        }))
                    })),
            )
    }
}

fn heading(title: &'static str, text: &'static str, cx: &gpui_kit::App) -> Div {
    div().v_flex().gap_1().child(div().text_2xl().font_semibold().child(title)).child(muted(text, cx))
}

fn muted(text: impl Into<SharedString>, cx: &gpui_kit::App) -> Div {
    div().text_sm().text_color(cx.theme().muted_foreground).child(text.into())
}

fn card(cx: &gpui_kit::App) -> Div {
    div().v_flex().gap_3().p_4().border_1().border_color(cx.theme().border).rounded(cx.theme().radius)
}

fn labelled(label: &'static str, field: impl IntoElement) -> Div {
    div().v_flex().gap_1().child(div().text_sm().font_semibold().child(label)).child(field)
}

fn file_row(
    id: &'static str,
    label: &'static str,
    path: Option<&Path>,
    empty: &'static str,
    choose: impl Fn(&ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
    cx: &gpui_kit::App,
) -> Div {
    let name = path.and_then(Path::file_name).map_or(empty.into(), |n| n.to_string_lossy().into_owned());
    div()
        .h_flex()
        .gap_3()
        .child(div().w(px(72.)).flex_none().text_sm().font_semibold().child(label))
        .child(div().flex_1().min_w_0().truncate().text_sm().when(path.is_none(), |d| d.text_color(cx.theme().muted_foreground)).child(name))
        .child(Button::new(id).label("Choose…").on_click(choose))
}

fn person_row(person: &Person, host_file: Option<&FileInfo>, cx: &gpui_kit::App) -> Div {
    let mut name = person.name.clone();
    if person.me {
        name.push_str(" (you)");
    }
    let status = if person.host {
        Tag::primary().child("Host")
    } else {
        match person.state {
            Status::Synced => Tag::success().child("In sync"),
            Status::Adjusting => Tag::warning().child("Catching up"),
            Status::Away => Tag::secondary().child("Not following"),
            Status::Waiting => Tag::secondary().child("Not ready"),
        }
    };
    let detail = match (&person.file, host_file) {
        (None, _) => "No video open".to_owned(),
        (Some(file), Some(host)) if !person.host => match compare(host, file) {
            FileMatch::Same => file.name.clone(),
            FileMatch::OtherCopy => format!("{} · different copy, same length", file.name),
            FileMatch::Different => format!("{} · different length from the host's video", file.name),
        },
        (Some(file), _) => file.name.clone(),
    };
    div()
        .h_flex()
        .gap_3()
        .justify_between()
        .py_1()
        .child(div().v_flex().flex_1().min_w_0().child(div().truncate().child(name)).child(muted(detail, cx).truncate()))
        .child(status)
}

impl Render for App {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = match &self.party {
            Some(party) => self.room_page(party, cx),
            None => self.start_page(cx),
        };
        div()
            .id("page")
            .size_full()
            .overflow_y_scroll()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .p_5()
            .child(page)
    }
}

fn main() {
    gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(|cx| {
        gpui_kit::init(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(None, size(px(480.), px(700.)), cx)),
            window_min_size: Some(size(px(380.), px(480.))),
            titlebar: Some(TitlebarOptions { title: Some("VLC Watch Party".into()), ..Default::default() }),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| App::new(window, cx))).detach_and_log_err(cx);
    });
}
