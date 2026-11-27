#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod extract;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use iced::keyboard::{self, Key, key::Named};
use iced::widget::{
    button, column, container, progress_bar, row, space, svg, text, text_input, tooltip,
};
use iced::{
    Alignment, Background, Border, Color, Element, Event, Font, Length, Size, Subscription, Task,
    Theme, clipboard, event, time, window,
};

use extract::{GameInfo, OutputSummary, find_default_game_dir, format_bytes, inspect_game, run_generation};

const ICON_SVG: &[u8] = include_bytes!("../assets/islekey.svg");
const SUN_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor"><path d="M12 3a1 1 0 0 1 1 1v1a1 1 0 1 1-2 0V4a1 1 0 0 1 1-1zm0 15a1 1 0 0 1 1 1v1a1 1 0 1 1-2 0v-1a1 1 0 0 1 1-1zm8-7a1 1 0 0 1 0 2h-1a1 1 0 1 1 0-2h1zM5 11a1 1 0 1 1 0 2H4a1 1 0 1 1 0-2h1zm12.66-5.66a1 1 0 0 1 0 1.41l-.71.71a1 1 0 1 1-1.41-1.41l.71-.71a1 1 0 0 1 1.41 0zM7.46 15.54a1 1 0 0 1 0 1.41l-.71.71a1 1 0 1 1-1.41-1.41l.71-.71a1 1 0 0 1 1.41 0zm10.2 1.41a1 1 0 0 1-1.41 0l-.71-.71a1 1 0 1 1 1.41-1.41l.71.71a1 1 0 0 1 0 1.41zM7.46 8.46a1 1 0 0 1-1.41 0l-.71-.71a1 1 0 0 1 1.41-1.41l.71.71a1 1 0 0 1 0 1.41zM12 8a4 4 0 1 0 0 8 4 4 0 0 0 0-8z"/></svg>"#;
const MOON_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor"><path d="M21 12.79A9 9 0 1 1 11.21 3 7 7 0 0 0 21 12.79z"/></svg>"#;
const CHECK_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"><path d="M3 8.5l3.2 3.2L13 4.5"/></svg>"#;

fn main() -> iced::Result {
    #[cfg(target_os = "linux")]
    register_linux_desktop_icon();

    #[cfg(target_os = "linux")]
    let platform_specific = window::settings::PlatformSpecific {
        application_id: "islekey".to_string(),
        ..Default::default()
    };
    #[cfg(not(target_os = "linux"))]
    let platform_specific = Default::default();

    iced::application(App::new, App::update, App::view)
        .title("IsleKey")
        .subscription(App::subscription)
        .theme(App::theme)
        .window(window::Settings {
            size: Size::new(560.0, 356.0),
            min_size: Some(Size::new(500.0, 356.0)),
            resizable: true,
            position: window::Position::Centered,
            icon: load_window_icon(),
            platform_specific,
            ..Default::default()
        })
        .run()
}

#[derive(Debug, Clone)]
enum Msg {
    GameChanged(String),
    OutChanged(String),
    Inspected(u64, GameInfo),
    BrowseGame,
    BrowseOut,
    GamePicked(Option<PathBuf>),
    OutPicked(Option<PathBuf>),
    ToggleTheme,
    Generate,
    Cancel,
    Tick,
    Done(Result<OutputSummary, String>),
    CopyAes,
    ResetCopied,
    OpenFolder,
}

struct App {
    game_dir: String,
    output_dir: String,
    game: Option<GameInfo>,
    seq: u64,
    running: bool,
    progress: f32,
    status: String,
    cancel: Option<Arc<AtomicBool>>,
    result: Option<OutputSummary>,
    error: Option<String>,
    copied: bool,
    dark: bool,
}

impl App {
    fn new() -> (Self, Task<Msg>) {
        let game_dir = find_default_game_dir();
        let initial = game_dir.clone();
        let app = Self {
            game_dir,
            output_dir: default_output_dir(),
            game: None,
            seq: 1,
            running: false,
            progress: 0.0,
            status: String::new(),
            cancel: None,
            result: None,
            error: None,
            copied: false,
            dark: true,
        };
        let task = Task::perform(
            async move { tokio::task::spawn_blocking(move || inspect_game(&initial)).await.unwrap_or_else(|_| inspect_game("")) },
            |info| Msg::Inspected(1, info),
        );
        (app, task)
    }

    fn theme(&self) -> Theme {
        let p = Palette::get(self.dark);
        Theme::custom(
            if self.dark { "IsleKey Dark" } else { "IsleKey Light" },
            iced::theme::Palette {
                background: p.bg,
                text: p.text,
                primary: p.accent,
                success: p.accent,
                warning: p.warn_fg,
                danger: p.err_fg,
            },
        )
    }

    fn subscription(&self) -> Subscription<Msg> {
        let keys = event::listen_with(|ev, _, _| match ev {
            Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. })
                if modifiers.control() && key == Key::Named(Named::Enter) =>
            {
                Some(Msg::Generate)
            }
            _ => None,
        });
        if self.running {
            Subscription::batch([keys, time::every(Duration::from_millis(50)).map(|_| Msg::Tick)])
        } else {
            keys
        }
    }

    fn update(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::GameChanged(val) => {
                self.game_dir = val.clone();
                self.seq += 1;
                let seq = self.seq;
                Task::perform(
                    async move {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        tokio::task::spawn_blocking(move || inspect_game(&val))
                            .await
                            .unwrap_or_else(|_| inspect_game(""))
                    },
                    move |info| Msg::Inspected(seq, info),
                )
            }
            Msg::OutChanged(val) => {
                self.output_dir = val;
                Task::none()
            }
            Msg::Inspected(seq, info) => {
                if seq == self.seq {
                    self.game = Some(info);
                }
                Task::none()
            }
            Msg::BrowseGame => {
                let s = self.game_dir.clone();
                Task::perform(async move { pick_folder("Select Game Folder", &s).await }, Msg::GamePicked)
            }
            Msg::BrowseOut => {
                let s = self.output_dir.clone();
                Task::perform(async move { pick_folder("Select Output Folder", &s).await }, Msg::OutPicked)
            }
            Msg::GamePicked(Some(p)) => self.update(Msg::GameChanged(p.to_string_lossy().into_owned())),
            Msg::OutPicked(Some(p)) => {
                self.output_dir = p.to_string_lossy().into_owned();
                Task::none()
            }
            Msg::GamePicked(None) | Msg::OutPicked(None) => Task::none(),
            Msg::ToggleTheme => {
                self.dark = !self.dark;
                Task::none()
            }
            Msg::Generate => {
                if self.running {
                    return Task::none();
                }
                if self.game_dir.trim().is_empty() {
                    self.error = Some("Select a game folder first.".into());
                    return Task::none();
                }
                if self.output_dir.trim().is_empty() {
                    self.error = Some("Select an output folder first.".into());
                    return Task::none();
                }

                self.running = true;
                self.error = None;
                self.progress = 12.0;
                self.status = "Extracting AES key & generating .usmap...".into();

                let cancel = Arc::new(AtomicBool::new(false));
                self.cancel = Some(cancel.clone());
                let (g, o) = (self.game_dir.clone(), self.output_dir.clone());
                Task::perform(async move { run_generation(g, o, cancel).await }, Msg::Done)
            }
            Msg::Cancel => {
                if let Some(ref c) = self.cancel {
                    c.store(true, Ordering::Relaxed);
                }
                self.status = "Cancelling...".into();
                Task::none()
            }
            Msg::Tick => {
                if self.running && self.progress < 92.0 {
                    self.progress = (self.progress + (92.0 - self.progress) * 0.06).min(92.0);
                }
                Task::none()
            }
            Msg::Done(res) => {
                self.running = false;
                self.cancel = None;
                self.progress = 0.0;
                self.status.clear();
                match res {
                    Ok(out) => {
                        self.game = Some(out.game.clone());
                        self.result = Some(out);
                        self.error = None;
                    }
                    Err(e) if e != "Cancelled" => self.error = Some(e),
                    Err(_) => {}
                }
                Task::none()
            }
            Msg::CopyAes => {
                let Some(hex) = self.result.as_ref().and_then(|r| r.aes.as_ref()).map(|k| k.hex.clone()) else {
                    return Task::none();
                };
                self.copied = true;
                Task::batch([
                    clipboard::write(hex),
                    Task::perform(tokio::time::sleep(Duration::from_millis(1200)), |_| Msg::ResetCopied),
                ])
            }
            Msg::ResetCopied => {
                self.copied = false;
                Task::none()
            }
            Msg::OpenFolder => {
                let dir = self
                    .result
                    .as_ref()
                    .map(|r| r.output_dir.clone())
                    .unwrap_or_else(|| PathBuf::from(self.output_dir.trim()));
                let _ = std::fs::create_dir_all(&dir);
                if let Err(e) = open::that_detached(&dir) {
                    self.error = Some(format!("Could not open folder: {e}"));
                }
                Task::none()
            }
        }
    }

    fn view(&self) -> Element<'_, Msg> {
        let p = Palette::get(self.dark);

        let header = self.view_header(p);
        let paths = self.view_paths(p);
        let actions = self.view_actions(p);
        let bottom = self.view_bottom(p);

        container(column![header, paths, actions, bottom].spacing(14))
            .width(Length::Fill)
            .height(Length::Fill)
            .padding([20, 22])
            .style(move |_| box_style(p.bg, Color::TRANSPARENT, 0.0))
            .into()
    }

    fn view_header(&self, p: Palette) -> Element<'_, Msg> {
        let (label, bg, bd, fg, tip) = match &self.game {
            Some(g) if g.is_valid => (
                g.engine_version.clone().unwrap_or_else(|| "Ready".into()),
                p.accent_bg,
                p.accent_bd,
                p.accent_fg,
                format!(
                    "{} ({})\n{} ({})",
                    g.exe_path.as_ref().and_then(|x| x.file_name()).and_then(|n| n.to_str()).unwrap_or("Shipping.exe"),
                    format_bytes(g.exe_size),
                    g.containers(),
                    format_bytes(g.archive_bytes)
                ),
            ),
            Some(g) => (
                "Not found".into(),
                p.warn_bg,
                p.warn_bd,
                p.warn_fg,
                g.error.clone().unwrap_or_else(|| "Invalid folder".into()),
            ),
            None => ("...".into(), p.surface, p.border, p.muted, "Scanning...".into()),
        };

        let dot = container(space::horizontal().width(7))
            .width(7)
            .height(7)
            .style(move |_| box_style(fg, Color::TRANSPARENT, 4.0));

        let pill = tooltip(
            container(row![dot, txt(label).size(12).color(fg)].spacing(6).align_y(Alignment::Center))
                .padding([5, 10])
                .style(move |_| box_style(bg, bd, 14.0)),
            container(txt(tip).size(12).color(p.text))
                .padding([6, 10])
                .style(move |_| box_style(p.surface, p.border, 7.0)),
            tooltip::Position::Bottom,
        );

        let theme_icon = svg(svg::Handle::from_memory(if self.dark { SUN_SVG } else { MOON_SVG }))
            .width(15)
            .height(15)
            .style(move |_, _| svg::Style { color: Some(p.text) });

        let theme_btn = button(container(theme_icon).center_x(Length::Fill).center_y(Length::Fill))
            .width(32)
            .height(32)
            .padding(0)
            .style(subtle_btn(p))
            .on_press(Msg::ToggleTheme);

        row![
            svg(svg::Handle::from_memory(ICON_SVG)).width(34).height(34),
            space::horizontal().width(10),
            txt("IsleKey").size(19).font(bold()).color(p.text),
            space::horizontal(),
            pill,
            space::horizontal().width(8),
            theme_btn,
        ]
        .align_y(Alignment::Center)
        .into()
    }

    fn view_paths(&self, p: Palette) -> Element<'_, Msg> {
        let mut g_in = text_input("Select The Isle folder", &self.game_dir).size(13).padding([8, 10]).style(field_style(p, 8.0));
        let mut o_in = text_input("Select output folder", &self.output_dir).size(13).padding([8, 10]).style(field_style(p, 8.0));
        let mut g_btn = button(txt("Browse").size(13)).padding([8, 13]).style(subtle_btn(p));
        let mut o_btn = button(txt("Browse").size(13)).padding([8, 13]).style(subtle_btn(p));
        if !self.running {
            g_in = g_in.on_input(Msg::GameChanged);
            o_in = o_in.on_input(Msg::OutChanged);
            g_btn = g_btn.on_press(Msg::BrowseGame);
            o_btn = o_btn.on_press(Msg::BrowseOut);
        }

        let mut col = column![
            row![txt("Game").size(13).color(p.muted).width(54), g_in, g_btn].spacing(10).align_y(Alignment::Center)
        ]
        .spacing(10);

        if let Some(err) = self.game.as_ref().filter(|g| !g.is_valid).and_then(|g| g.error.as_deref()) {
            col = col.push(row![space::horizontal().width(64), txt(err).size(12).color(p.warn_fg)]);
        }

        col.push(
            row![txt("Output").size(13).color(p.muted).width(54), o_in, o_btn].spacing(10).align_y(Alignment::Center),
        )
        .into()
    }

    fn view_actions(&self, p: Palette) -> Element<'_, Msg> {
        let mut gen_btn = button(
            container(txt(if self.running { "Generating..." } else { "Generate" }).size(14.5).font(semibold()).color(Color::WHITE))
                .center_x(Length::Fill)
                .center_y(Length::Fill),
        )
        .width(Length::Fill)
        .height(42)
        .style(move |_, s| {
            let bg = match s {
                button::Status::Hovered => p.accent_hover,
                button::Status::Pressed => p.accent_pressed,
                button::Status::Disabled => Color { a: 0.55, ..p.accent },
                button::Status::Active => p.accent,
            };
            button::Style { background: Some(Background::Color(bg)), text_color: Color::WHITE, border: Border { radius: 9.0.into(), ..Default::default() }, ..Default::default() }
        });
        if !self.running {
            gen_btn = gen_btn.on_press(Msg::Generate);
        }

        let mut r = row![gen_btn].spacing(8).align_y(Alignment::Center);
        if self.running {
            r = r.push(
                button(container(txt("Cancel").size(13.5).font(semibold()).color(Color::WHITE)).center_y(Length::Fill))
                    .height(42)
                    .padding([0, 16])
                    .style(|_, s| button::Style {
                        background: Some(Background::Color(match s {
                            button::Status::Hovered | button::Status::Pressed => rgb(0xB9, 0x1C, 0x1C),
                            _ => rgb(0xDC, 0x26, 0x26),
                        })),
                        text_color: Color::WHITE,
                        border: Border { radius: 9.0.into(), ..Default::default() },
                        ..Default::default()
                    })
                    .on_press(Msg::Cancel),
            );
        }
        r.into()
    }

    fn view_bottom(&self, p: Palette) -> Element<'_, Msg> {
        if self.running {
            let bar = progress_bar(0.0..=100.0, self.progress).girth(5).style(move |_| progress_bar::Style {
                background: Background::Color(p.border),
                bar: Background::Color(p.accent),
                border: Border { radius: 3.0.into(), ..Default::default() },
            });
            return container(column![bar, txt(&self.status).size(12.5).color(p.muted)].spacing(10))
                .width(Length::Fill)
                .height(Length::Fill)
                .padding([16, 16])
                .center_y(Length::Fill)
                .style(move |_| box_style(p.surface, p.border, 10.0))
                .into();
        }

        if let Some(ref err) = self.error {
            return container(txt(err).size(12.5).color(p.err_fg))
                .width(Length::Fill)
                .height(Length::Fill)
                .padding([12, 14])
                .center_y(Length::Fill)
                .style(move |_| box_style(p.err_bg, p.err_bd, 10.0))
                .into();
        }

        let (aes_text, verified, can_copy) = match &self.result {
            Some(r) => match &r.aes {
                Some(k) => (k.hex.as_str(), true, true),
                None => ("Unencrypted", false, false),
            },
            None => ("", false, false),
        };

        let mut aes_lbl = row![txt("AES").size(12.5).color(p.muted)].spacing(5).align_y(Alignment::Center);
        if verified {
            aes_lbl = aes_lbl.push(
                svg(svg::Handle::from_memory(CHECK_SVG))
                    .width(12)
                    .height(12)
                    .style(move |_, _| svg::Style { color: Some(p.accent_fg) }),
            );
        }

        let aes_box = text_input("Not generated yet", aes_text)
            .font(Font::MONOSPACE)
            .size(12)
            .padding([7, 9])
            .style(field_style(p, 7.0));

        let mut copy_btn = button(container(txt(if self.copied { "Copied" } else { "Copy" }).size(13)).center_x(Length::Fill))
            .width(98)
            .padding([7, 10])
            .style(subtle_btn(p));
        if can_copy {
            copy_btn = copy_btn.on_press(Msg::CopyAes);
        }

        let (usmap_name, usmap_size, usmap_col) = match &self.result {
            Some(r) => (
                r.usmap.path.file_name().and_then(|n| n.to_str()).unwrap_or("mappings.usmap").to_string(),
                format_bytes(r.usmap.size),
                p.text,
            ),
            None => ("Not generated yet".into(), String::new(), p.muted),
        };

        let mut u_info = row![txt(usmap_name).size(13).font(medium()).color(usmap_col)]
            .spacing(8)
            .width(Length::Fill)
            .align_y(Alignment::Center);
        if !usmap_size.is_empty() {
            u_info = u_info.push(txt(usmap_size).size(12).color(p.muted));
        }

        let open_btn = button(container(txt("Open Folder").size(13)).center_x(Length::Fill))
            .width(98)
            .padding([7, 10])
            .style(subtle_btn(p))
            .on_press(Msg::OpenFolder);

        container(
            column![
                row![container(aes_lbl).width(52), aes_box, copy_btn].spacing(10).align_y(Alignment::Center),
                row![container(txt("USMAP").size(12.5).color(p.muted)).width(52), u_info, open_btn].spacing(10).align_y(Alignment::Center),
            ]
            .spacing(10),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .padding([12, 14])
        .center_y(Length::Fill)
        .style(move |_| box_style(p.surface, p.border, 10.0))
        .into()
    }
}

#[derive(Clone, Copy)]
struct Palette {
    bg: Color,
    surface: Color,
    field: Color,
    border: Color,
    text: Color,
    muted: Color,
    accent: Color,
    accent_hover: Color,
    accent_pressed: Color,
    accent_bg: Color,
    accent_bd: Color,
    accent_fg: Color,
    warn_bg: Color,
    warn_bd: Color,
    warn_fg: Color,
    err_bg: Color,
    err_bd: Color,
    err_fg: Color,
    btn: Color,
    btn_hover: Color,
}

impl Palette {
    fn get(dark: bool) -> Self {
        if dark {
            Self {
                bg: rgb(0x0F, 0x13, 0x1A), surface: rgb(0x16, 0x1C, 0x26), field: rgb(0x0C, 0x10, 0x16),
                border: rgb(0x26, 0x30, 0x42), text: rgb(0xF1, 0xF5, 0xF9), muted: rgb(0x8A, 0x99, 0xB0),
                accent: rgb(0x10, 0xB9, 0x81), accent_hover: rgb(0x05, 0x96, 0x69), accent_pressed: rgb(0x04, 0x78, 0x57),
                accent_bg: rgb(0x10, 0x29, 0x22), accent_bd: rgb(0x1D, 0x4B, 0x3D), accent_fg: rgb(0x34, 0xD3, 0x99),
                warn_bg: rgb(0x2B, 0x20, 0x10), warn_bd: rgb(0x5A, 0x40, 0x18), warn_fg: rgb(0xFB, 0xBF, 0x24),
                err_bg: rgb(0x2D, 0x15, 0x19), err_bd: rgb(0x68, 0x21, 0x2A), err_fg: rgb(0xF8, 0x71, 0x71),
                btn: rgb(0x1B, 0x23, 0x30), btn_hover: rgb(0x24, 0x2E, 0x3F),
            }
        } else {
            Self {
                bg: rgb(0xF6, 0xF8, 0xFB), surface: rgb(0xFF, 0xFF, 0xFF), field: rgb(0xFF, 0xFF, 0xFF),
                border: rgb(0xDC, 0xE3, 0xEE), text: rgb(0x0F, 0x17, 0x2A), muted: rgb(0x64, 0x74, 0x8B),
                accent: rgb(0x05, 0x96, 0x69), accent_hover: rgb(0x04, 0x78, 0x57), accent_pressed: rgb(0x06, 0x5F, 0x46),
                accent_bg: rgb(0xEC, 0xFD, 0xF5), accent_bd: rgb(0xA7, 0xF3, 0xD0), accent_fg: rgb(0x04, 0x78, 0x57),
                warn_bg: rgb(0xFF, 0xFB, 0xEB), warn_bd: rgb(0xFD, 0xE6, 0x8A), warn_fg: rgb(0xB4, 0x53, 0x09),
                err_bg: rgb(0xFE, 0xF2, 0xF2), err_bd: rgb(0xFE, 0xCA, 0xCA), err_fg: rgb(0xB9, 0x1C, 0x1C),
                btn: rgb(0xFF, 0xFF, 0xFF), btn_hover: rgb(0xEE, 0xF2, 0xF7),
            }
        }
    }
}

const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color::from_rgb(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0)
}

fn txt<'a>(content: impl text::IntoFragment<'a>) -> text::Text<'a> {
    text(content).shaping(text::Shaping::Advanced)
}

const fn bold() -> Font { Font { weight: iced::font::Weight::Bold, ..Font::DEFAULT } }
const fn semibold() -> Font { Font { weight: iced::font::Weight::Semibold, ..Font::DEFAULT } }
const fn medium() -> Font { Font { weight: iced::font::Weight::Medium, ..Font::DEFAULT } }

fn box_style(bg: Color, border: Color, radius: f32) -> container::Style {
    container::Style {
        background: Some(Background::Color(bg)),
        border: Border { color: border, width: if border.a > 0.0 { 1.0 } else { 0.0 }, radius: radius.into() },
        ..Default::default()
    }
}

fn subtle_btn(p: Palette) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, s| button::Style {
        background: Some(Background::Color(match s {
            button::Status::Hovered | button::Status::Pressed => p.btn_hover,
            _ => p.btn,
        })),
        text_color: if matches!(s, button::Status::Disabled) { p.muted } else { p.text },
        border: Border { color: p.border, width: 1.0, radius: 8.0.into() },
        ..Default::default()
    }
}

fn field_style(p: Palette, radius: f32) -> impl Fn(&Theme, text_input::Status) -> text_input::Style {
    move |_, s| text_input::Style {
        background: Background::Color(p.field),
        border: Border {
            color: if matches!(s, text_input::Status::Focused { .. }) { p.accent } else { p.border },
            width: 1.0,
            radius: radius.into(),
        },
        icon: p.muted,
        placeholder: p.muted,
        value: p.text,
        selection: Color { a: 0.35, ..p.accent },
    }
}

async fn pick_folder(title: &str, start: &str) -> Option<PathBuf> {
    let mut dlg = rfd::AsyncFileDialog::new().set_title(title);
    let p = PathBuf::from(start.trim());
    if p.is_dir() {
        dlg = dlg.set_directory(p);
    }
    dlg.pick_folder().await.map(|h| h.path().to_path_buf())
}

fn default_output_dir() -> String {
    if let Ok(appimage) = std::env::var("APPIMAGE") {
        if let Some(dir) = PathBuf::from(appimage).parent() {
            return dir.join("output").to_string_lossy().into_owned();
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let mut dir = exe.parent();
        for _ in 0..6 {
            let Some(cur) = dir else { break };
            if cur.join("tools").is_dir() {
                return cur.join("output").to_string_lossy().into_owned();
            }
            dir = cur.parent();
        }
        if let Some(parent) = exe.parent() {
            let s = parent.to_string_lossy();
            if !s.contains("target") {
                return parent.join("output").to_string_lossy().into_owned();
            }
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")).join("output").to_string_lossy().into_owned()
}

fn load_window_icon() -> Option<window::Icon> {
    let tree = resvg::usvg::Tree::from_data(ICON_SVG, &resvg::usvg::Options::default()).ok()?;
    let mut pix = resvg::tiny_skia::Pixmap::new(64, 64)?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(64.0 / tree.size().width(), 64.0 / tree.size().height()),
        &mut pix.as_mut(),
    );
    let mut rgba = pix.take();
    for px in rgba.chunks_exact_mut(4) {
        let a = px[3] as u16;
        if a > 0 && a < 255 {
            for c in &mut px[..3] {
                *c = ((*c as u16 * 255) / a).min(255) as u8;
            }
        }
    }
    window::icon::from_rgba(rgba, 64, 64).ok()
}

#[cfg(target_os = "linux")]
fn render_icon_png(size: u32) -> Option<Vec<u8>> {
    let tree = resvg::usvg::Tree::from_data(ICON_SVG, &resvg::usvg::Options::default()).ok()?;
    let mut pix = resvg::tiny_skia::Pixmap::new(size, size)?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(
            size as f32 / tree.size().width(),
            size as f32 / tree.size().height(),
        ),
        &mut pix.as_mut(),
    );
    pix.encode_png().ok()
}

#[cfg(target_os = "linux")]
fn register_linux_desktop_icon() {
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    let Some(data_home) = data_home else { return };

    let svg_dir = data_home.join("icons/hicolor/scalable/apps");
    let png_dir = data_home.join("icons/hicolor/256x256/apps");
    let app_dir = data_home.join("applications");
    let _ = std::fs::create_dir_all(&svg_dir);
    let _ = std::fs::create_dir_all(&png_dir);
    let _ = std::fs::create_dir_all(&app_dir);

    let svg_path = svg_dir.join("islekey.svg");
    let svg_changed = std::fs::read(&svg_path).ok().as_deref() != Some(ICON_SVG);
    if svg_changed {
        let _ = std::fs::write(&svg_path, ICON_SVG);
    }

    let png_path = png_dir.join("islekey.png");
    if svg_changed || !png_path.is_file() {
        if let Some(png) = render_icon_png(256) {
            let _ = std::fs::write(&png_path, png);
        }
    }

    let desktop_path = app_dir.join("islekey.desktop");
    let desktop_existed = desktop_path.is_file();
    let can_write = match std::fs::read_to_string(&desktop_path) {
        Ok(existing) => existing.contains("# managed by islekey"),
        Err(_) => true,
    };
    if can_write {
        let exec = std::env::var("APPIMAGE")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| std::env::current_exe().ok().map(|p| p.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "islekey".into());
        let icon = if png_path.is_file() { &png_path } else { &svg_path };
        let content = format!(
            "[Desktop Entry]\n\
             # managed by islekey\n\
             Type=Application\n\
             Name=IsleKey\n\
             Comment=AES-256 key extractor and static .usmap generator for The Isle\n\
             Exec=\"{}\"\n\
             Icon={}\n\
             StartupWMClass=islekey\n\
             Terminal=false\n\
             NoDisplay=true\n",
            exec.replace('\\', "\\\\").replace('"', "\\\""),
            icon.display(),
        );
        if std::fs::write(&desktop_path, content).is_ok() && !desktop_existed {
            let _ = std::process::Command::new("kbuildsycoca6")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }
}
