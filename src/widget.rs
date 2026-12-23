#![allow(dead_code)]
use data::Config;
use iced::advanced::text;
use iced::widget::text::LineHeight;
use iced::{Color, Widget};

pub use self::anchored_overlay::anchored_overlay;
pub use self::color_picker::color_picker;
pub use self::context_menu::context_menu;
pub use self::decorate::decorate;
pub use self::double_pass::double_pass;
pub use self::font_style_pick_list::font_style_pick_list;
pub use self::key_press::{key_press, on_key};
pub use self::message_content::message_content;
pub use self::modal::modal;
pub use self::notify_visibility::notify_visibility;
pub use self::preview::preview_content;
pub use self::reply::reply_preview_content;
pub use self::selectable_rich_text::selectable_rich_text;
pub use self::selectable_text::selectable_text;
pub use self::shortcut::shortcut;
pub use self::tooltip::tooltip;
use crate::appearance::theme::{self, ICON_SIZE, TEXT_SIZE};
use crate::{Theme, font};

pub mod anchored_overlay;
pub mod animated_image;
pub mod bubble;
pub mod color_picker;
pub mod context_menu;
pub mod decorate;
pub mod double_pass;
pub mod font_style_pick_list;
pub mod key_press;
pub mod message_content;
pub mod modal;
pub mod notify_visibility;
pub mod pick_list;
pub mod preview;
pub mod reaction_row;
pub mod reply;
pub mod selectable_rich_text;
pub mod selectable_text;
pub mod shortcut;
pub mod text_color_svg;
pub mod text_editor_key_bindings;
pub mod tooltip;
pub mod user_display;

pub type Renderer = iced::Renderer;
pub type Element<'a, Message> = iced::Element<'a, Message, Theme, Renderer>;
pub type Content<'a, Message, T, W> =
    iced::widget::pane_grid::Content<'a, Message, T, W, Theme, Renderer>;
pub type TitleBar<'a, Message, W> =
    iced::widget::pane_grid::TitleBar<'a, Message, W, Theme, Renderer>;
pub type Column<'a, Message> = iced::widget::Column<Element<'a, Message>>;
pub type Row<'a, Message> = iced::widget::Row<Element<'a, Message>>;
pub type Text<'a> = iced::widget::Text<'a, Theme>;
pub type Container<'a, W> = iced::widget::Container<'a, W, Theme>;
pub type Button<'a, Message, W> = iced::widget::Button<'a, Message, W, Theme>;

#[derive(Clone, Copy)]
pub enum Marker {
    Dot,
    Expand,
    Contract,
    None,
}

pub fn text<'a>(
    content: impl iced::widget::text::IntoFragment<'a>,
) -> Text<'a> {
    iced::widget::text(content)
}

pub trait TextExt<'a>: Sized {
    fn size_maybe(self, size: Option<f32>) -> Self;
}

impl<'a> TextExt<'a> for Text<'a> {
    fn size_maybe(self, size: Option<f32>) -> Self {
        if let Some(s) = size {
            self.size(s)
        } else {
            self
        }
    }
}

pub fn message_marker<'a, M>(
    marker: Marker,
    width: Option<f32>,
    config: &'a Config,
    style: impl Fn(&Theme) -> selectable_text::Style + 'a,
    on_press: Option<M>,
) -> Element<'a, M>
where
    M: Clone + 'a,
{
    let font_size = config.font.size.map_or(TEXT_SIZE, f32::from);

    let def_line_height = 1.3;
    let cfg_line_height = config.font.line_height.unwrap_or(def_line_height);
    let line_height_ratio = cfg_line_height / def_line_height;

    let (text, font_size, line_height) = match marker {
        Marker::Dot => (
            "\u{E000}",
            font_size * font::MESSAGE_MARKER_FONT_SCALE,
            LineHeight::Relative(
                cfg_line_height / font::MESSAGE_MARKER_FONT_SCALE,
            ),
        ),
        Marker::Expand => (
            "\u{E001}",
            font_size * 0.75,
            LineHeight::Relative(1.75 * line_height_ratio),
        ),
        Marker::Contract => (
            "\u{E002}",
            font_size * 0.75,
            LineHeight::Relative(1.75 * line_height_ratio),
        ),
        Marker::None => ("", font_size, LineHeight::Relative(1.0)),
    };

    let mut marker: Element<'a, M> = selectable_text(text)
        .line_height(line_height)
        .font(*font::ICON)
        .style(style)
        .size(font_size)
        .shaping(text::Shaping::Basic)
        .boxed();

    if let Some(on_press) = on_press {
        marker = button::transparent_button(marker, on_press).boxed();
    }

    if let Some(width) = width {
        iced::widget::container(marker)
            .width(width)
            .align_x(text::Alignment::Right)
            .boxed()
    } else {
        marker
    }
}

pub fn color_dot<'a, M>(color: Color) -> impl Widget<M, Theme, Renderer> + 'a {
    selectable_text(String::from("\u{E017}"))
        .line_height(LineHeight::Relative(1.0))
        .font(*font::ICON)
        .style(move |theme| theme::selectable_text::color_dot(theme, color))
        .size(ICON_SIZE)
}

pub mod button {
    use iced::Widget;

    use crate::Theme;
    use crate::appearance::theme;
    use crate::widget::Renderer;

    /// Transparent button which simply makes the given content
    /// into a clickable button without additional styling.
    pub fn transparent_button<'a, Message>(
        content: impl Widget<Message, Theme, Renderer> + 'a,
        message: Message,
    ) -> impl Widget<Message, Theme, Renderer> + 'a
    where
        Message: Clone + 'a,
    {
        iced::widget::button(content)
            .padding(0)
            .style(theme::button::bare)
            .on_press(message)
    }
}

pub mod image {
    use iced::{ContentFit, Length, Widget, widget};

    use super::Element;

    pub fn from_data<'a, Message>(
        data: &data::Image,
        round_corners: bool,
        content_fit: ContentFit,
    ) -> Element<'a, Message> {
        match data.format {
            data::image::Format::Raster(_) => widget::image(&data.path)
                .border_radius(if round_corners { 4 } else { 0 })
                .content_fit(content_fit)
                .boxed(),
            data::image::Format::Svg => {
                widget::svg(widget::svg::Handle::from_path(&data.path))
                    .width(Length::Shrink)
                    .content_fit(content_fit)
                    .boxed()
            }
        }
    }
}
