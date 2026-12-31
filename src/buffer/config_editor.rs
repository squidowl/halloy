use std::ops::Range;

use data::Config;
use data::config::buffer::text_input::KeyBindings;
use iced::widget::text::Wrapping;
use iced::widget::text::highlighter::Style;
use iced::widget::{
    self, Space, column, container, operation, row, rule, text, text_editor,
};
use iced::{Length, Task, Widget, highlighter, padding};

use crate::appearance::theme;
use crate::widget::{Element, Renderer, text_editor_key_bindings, tooltip};
use crate::{Theme, font, icon};

#[derive(Debug, Clone)]
pub enum Message {
    Action(text_editor::Action),
    Save,
    Refresh,
    Kill(text_editor_key_bindings::Kill, bool),
    Indent(usize),
    OpenDirectory,
    OpenConfigFile,
    Saved(String, Result<(), String>),
}

pub enum Event {
    ConfigSaved,
}

#[derive(Debug, Clone)]
struct Error {
    /// Single-line summary shown in the footer.
    message: String,
    /// Full rendered error shown on hover, when available.
    details: Option<String>,
    /// Zero-indexed line to mark in the editor, when available.
    line: Option<usize>,
}

impl Error {
    fn message(message: String) -> Self {
        Self {
            message,
            details: None,
            line: None,
        }
    }

    fn parse(error: &data::config::Error) -> Self {
        let data::config::Error::Parse(parse) = error else {
            return Self::message(error.to_string());
        };

        Self {
            message: match parse.line {
                Some(line) => format!("line {}: {}", line + 1, parse.message),
                None => parse.message.clone(),
            },
            details: Some(parse.details.clone()),
            line: parse.line,
        }
    }
}

#[derive(Debug)]
pub struct ConfigEditor {
    id: widget::Id,
    content: text_editor::Content,
    saved_text: String,
    dirty: bool,
    error: Option<Error>,
}

impl Clone for ConfigEditor {
    fn clone(&self) -> Self {
        Self {
            id: self.id.clone(),
            content: text_editor::Content::with_text(&self.content.text()),
            saved_text: self.saved_text.clone(),
            dirty: self.dirty,
            error: self.error.clone(),
        }
    }
}

impl Default for ConfigEditor {
    fn default() -> Self {
        Self::new()
    }
}

impl ConfigEditor {
    pub fn new() -> Self {
        let (text, error) = read_config();

        Self {
            id: widget::Id::unique(),
            content: text_editor::Content::with_text(&text),
            saved_text: text,
            dirty: false,
            error,
        }
    }

    pub fn focus(&self) -> Task<Message> {
        let id = self.id.clone();

        operation::is_focused(id.clone()).then(move |is_focused| {
            if is_focused {
                Task::none()
            } else {
                operation::focus(id.clone())
            }
        })
    }

    pub fn has_unsaved_changes(&self) -> bool {
        self.dirty
    }

    fn is_dirty(&self) -> bool {
        self.content.text() != self.saved_text
    }

    pub fn config_reloaded(&mut self, error: Option<&data::config::Error>) {
        self.error = error.map(Error::parse);
    }

    fn move_cursor(&mut self, motion: text_editor::Motion) {
        let action = text_editor::Action::Move(motion);
        self.content.perform(action);
    }

    pub fn scroll_up_page(&mut self) {
        self.move_cursor(text_editor::Motion::PageUp);
    }

    pub fn scroll_down_page(&mut self) {
        self.move_cursor(text_editor::Motion::PageDown);
    }

    pub fn scroll_to_start(&mut self) {
        self.move_cursor(text_editor::Motion::DocumentStart);
    }

    pub fn scroll_to_end(&mut self) {
        self.move_cursor(text_editor::Motion::DocumentEnd);
    }

    pub fn update(
        &mut self,
        message: Message,
        config: &Config,
    ) -> (Task<Message>, Option<Event>) {
        match message {
            Message::Action(action) => {
                let is_edit = action.is_edit();

                if is_edit {
                    self.error = None;
                }

                self.content.perform(action);

                if is_edit {
                    self.dirty = self.is_dirty();
                }

                (Task::none(), None)
            }
            Message::Indent(n) => {
                self.content.perform(text_editor::Action::Edit(
                    text_editor::Edit::Paste(std::sync::Arc::new(
                        " ".repeat(n),
                    )),
                ));

                self.error = None;
                self.dirty = self.is_dirty();

                (Task::none(), None)
            }
            Message::Kill(kill, save_to_clipboard) => {
                let task = text_editor_key_bindings::perform_kill(
                    &mut self.content,
                    kill,
                    save_to_clipboard,
                    config.buffer.text_input.kill_to_clipboard,
                );

                self.dirty = self.is_dirty();
                self.error = None;

                (task, None)
            }
            Message::Refresh => {
                let (text, error) = read_config();

                self.content = text_editor::Content::with_text(&text);
                self.saved_text = text;
                self.dirty = false;
                self.error = error;

                (Task::none(), None)
            }
            Message::Save => {
                let contents = self.content.text();
                let saved_text = contents.clone();

                (
                    Task::perform(
                        async move {
                            tokio::fs::write(Config::path(), contents)
                                .await
                                .map_err(|error| error.to_string())
                        },
                        move |result| Message::Saved(saved_text, result),
                    ),
                    None,
                )
            }
            Message::OpenDirectory => {
                let _ = crate::open_url::open(Config::config_dir());

                (Task::none(), None)
            }
            Message::OpenConfigFile => {
                let _ = crate::open_url::open(Config::path());

                (Task::none(), None)
            }
            Message::Saved(saved_text, Ok(())) => {
                self.saved_text = saved_text;
                self.dirty = self.is_dirty();
                self.error = None;

                (Task::none(), Some(Event::ConfigSaved))
            }
            Message::Saved(_, Err(error)) => {
                self.error = Some(Error::message(error));

                (Task::none(), None)
            }
        }
    }
}

fn read_config() -> (String, Option<Error>) {
    match std::fs::read_to_string(Config::path()) {
        Ok(text) => (text, None),
        Err(error) => (String::new(), Some(Error::message(error.to_string()))),
    }
}

fn current_toml_section(
    content: &text_editor::Content,
    cursor_line: usize,
) -> Option<String> {
    content
        .lines()
        .take(cursor_line + 1)
        .filter_map(|line| {
            let line = line.text.trim();

            (line.starts_with('[')
                && line.ends_with(']')
                && !line.starts_with("[#"))
            .then(|| line.to_owned())
        })
        .last()
}

pub fn view<'a>(
    state: &'a ConfigEditor,
    config: &'a Config,
    theme: &'a Theme,
) -> impl Widget<Message, Theme, Renderer> + 'a {
    let file_path = text(format!("{}", Config::path().display()))
        .style(theme::text::secondary)
        .font_maybe(theme::font_style::secondary(theme).map(font::get));

    let cursor = state.content.cursor();
    let line = cursor.position.line + 1;
    let column =
        state
            .content
            .line(cursor.position.line)
            .map_or_default(|line| {
                unicode_segmentation::UnicodeSegmentation::graphemes(
                    &line.text[..cursor.position.index],
                    true,
                )
                .count()
            })
            + 1;
    let position = text(format!("{line}:{column}"))
        .style(theme::text::secondary)
        .font_maybe(theme::font_style::secondary(theme).map(font::get));

    let error_or_section = if let Some(error) = &state.error {
        tooltip(
            text(error.message.as_str())
                .style(theme::text::error)
                .font_maybe(theme::font_style::error(theme).map(font::get))
                .wrapping(Wrapping::None)
                .ellipsis(text::Ellipsis::End),
            error.details.as_deref(),
            tooltip::Position::Top,
            theme,
        )
    } else {
        let section =
            current_toml_section(&state.content, cursor.position.line);

        text(section.unwrap_or_default())
            .style(theme::text::secondary)
            .font_maybe(theme::font_style::secondary(theme).map(font::get))
            .wrapping(Wrapping::None)
            .ellipsis(text::Ellipsis::End)
            .boxed()
    };

    let first_row = row![
        file_path,
        Space::new().width(Length::Fill),
        Space::new().width(Length::Fill),
        position,
    ]
    .spacing(8)
    .align_y(iced::Alignment::Center);

    let dirty_indicator: Element<'a, Message> = if state.dirty {
        tooltip(
            icon::dot().style(theme::text::tertiary).size(8),
            Some("Unsaved changes"),
            tooltip::Position::Top,
            theme,
        )
    } else {
        Space::new().boxed()
    };

    let second_row = row![
        error_or_section,
        Space::new().width(Length::Fill),
        container(dirty_indicator)
            .width(12)
            .align_x(iced::Alignment::Center),
    ]
    .spacing(8)
    .align_y(iced::Alignment::Center);

    let info = column![first_row, second_row]
        .spacing(4)
        .padding(padding::bottom(6));

    let footer = container(
        column![container(rule::horizontal(1)).width(Length::Fill), info]
            .spacing(6),
    )
    .padding(padding::horizontal(4))
    .width(Length::Fill);

    let editor = text_editor(&state.content)
        .id(state.id.clone())
        .padding(8)
        .height(Length::Fill)
        .font(font::CODE.clone())
        .style(theme::text_editor::primary)
        .on_action(Message::Action)
        .key_binding(move |key_press| {
            if !key_press.is_focused {
                return None;
            }

            if matches!(
                config.buffer.text_input.key_bindings,
                KeyBindings::Emacs
            ) && let Some(binding) =
                text_editor_key_bindings::emacs(&key_press, |kill| {
                    text_editor::Binding::Custom(Message::Kill(kill, true))
                })
            {
                return Some(binding);
            }

            if let Some(binding) = text_editor_key_bindings::platform_kill(
                &key_press,
                state.content.selection().is_some(),
                |kill| text_editor::Binding::Custom(Message::Kill(kill, false)),
            ) {
                return Some(binding);
            }

            if matches!(
                key_press.key.as_ref(),
                iced::keyboard::Key::Named(iced::keyboard::key::Named::Tab)
            ) && !key_press.modifiers.shift()
                && !key_press.modifiers.control()
                && !key_press.modifiers.alt()
                && !key_press.modifiers.logo()
            {
                return Some(match config.config_editor.indent {
                    data::config::config_editor::Indent::Tab => {
                        text_editor::Binding::Insert('\t')
                    }
                    data::config::config_editor::Indent::Spaces(n) => {
                        text_editor::Binding::Custom(Message::Indent(n))
                    }
                });
            }

            text_editor::Binding::from_key_press(key_press)
        })
        .highlight_with::<ConfigParser>(
            Settings {
                inner: highlighter::Settings {
                    token: "toml".to_owned(),
                },
                error_line: state.error.as_ref().and_then(|error| error.line),
            },
            config_highlight,
        );

    let content = column![editor, footer].spacing(1).padding([2, 2]);

    container(content)
        .width(Length::Fill)
        .height(Length::Fill)
        .boxed()
}

#[derive(Debug, Clone, PartialEq)]
struct Settings {
    inner: highlighter::Settings,
    /// Zero-indexed line of a config parse error, marked as an error.
    error_line: Option<usize>,
}

enum Code {
    Syntax(iced::Code),
    Error,
}

// iced toml parser, with the config error lines.
struct ConfigParser {
    inner: highlighter::Parser,
    error_line: Option<usize>,
}

type ConfigCodeIterator<'a> =
    Box<dyn Iterator<Item = (Range<usize>, Code)> + 'a>;

impl ConfigParser {
    fn new(settings: &Settings) -> Self {
        Self {
            inner: highlighter::Parser::new(&settings.inner),
            error_line: settings.error_line,
        }
    }

    fn update(&mut self, settings: &Settings) {
        self.inner.update(&settings.inner);
        self.error_line = settings.error_line;
    }

    fn change_line(&mut self, line: usize) {
        self.inner.change_line(line);
    }

    fn parse_line(&mut self, line: &str) -> ConfigCodeIterator<'_> {
        if Some(self.inner.current_line()) == self.error_line {
            self.inner.parse_line(line).for_each(drop);

            Box::new(std::iter::once((0..line.len(), Code::Error)))
        } else {
            Box::new(
                self.inner
                    .parse_line(line)
                    .map(|(range, code)| (range, Code::Syntax(code))),
            )
        }
    }

    fn current_line(&self) -> usize {
        self.inner.current_line()
    }
}

impl text::Parser for ConfigParser {
    type Settings = Settings;
    type Output = Code;
    type Iterator<'a> = ConfigCodeIterator<'a>;

    fn new(settings: &Self::Settings) -> Self {
        Self::new(settings)
    }

    fn update(&mut self, new_settings: &Self::Settings) {
        self.update(new_settings);
    }

    fn change_line(&mut self, line: usize) {
        self.change_line(line);
    }

    fn parse_line(&mut self, line: &str) -> Self::Iterator<'_> {
        self.parse_line(line)
    }

    fn current_line(&self) -> usize {
        self.current_line()
    }
}

fn config_highlight(output: Code, theme: &Theme) -> Style {
    let background =
        data::appearance::theme::to_hsl(theme.styles().general.background);

    let syntax_theme = if background.lightness < 0.5 {
        iced::Theme::SolarizedDark
    } else {
        iced::Theme::SolarizedLight
    };

    match output {
        Code::Syntax(code) => code.highlight(&syntax_theme),
        Code::Error => Style {
            color: Some(theme.styles().text.error.color),
            style: None,
        },
    }
}
