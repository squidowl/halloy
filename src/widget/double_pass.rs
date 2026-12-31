//! A widget that uses a two pass layout.
//!
//! Layout from first pass is used as the limits for the second pass

use iced::advanced::{self, layout, widget};
use iced::{Element, Size, Widget};

use super::decorate;

/// Layout from first pass is used as the limits for the second pass
pub fn double_pass<'a, Message, Theme, Renderer>(
    first_pass: impl Widget<Message, Theme, Renderer> + 'a,
    second_pass: impl Widget<Message, Theme, Renderer> + 'a,
) -> impl Widget<Message, Theme, Renderer> + 'a
where
    Message: 'a,
    Theme: 'a,
    Renderer: advanced::Renderer + 'a,
{
    decorate(second_pass).layout(Layout {
        first_pass: first_pass.boxed(),
    })
}

struct Layout<'a, Message, Theme, Renderer> {
    first_pass: Element<'a, Message, Theme, Renderer>,
}

impl<'a, Message, Theme, Renderer>
    decorate::Layout<'a, Message, Theme, Renderer, ()>
    for Layout<'a, Message, Theme, Renderer>
where
    Message: 'a,
    Theme: 'a,
    Renderer: advanced::Renderer + 'a,
{
    fn layout(
        &mut self,
        _state: &mut (),
        second_pass: &mut iced::Element<'a, Message, Theme, Renderer>,
        tree: &mut iced::advanced::widget::Tree,
        renderer: &Renderer,
        limits: &iced::advanced::layout::Limits,
    ) {
        let mut first_pass_tree = widget::Tree::new(&self.first_pass);
        let first_pass = &mut self.first_pass;
        widget::Widget::diff(first_pass, &mut first_pass_tree);
        widget::Widget::layout(
            first_pass,
            &mut first_pass_tree,
            renderer,
            limits,
        );
        let size = first_pass_tree.size;

        let new_limits = layout::Limits::new(
            Size::ZERO,
            size
                // eliminate float precision issues if second pass
                // is fill
                .expand(Size::new(horizontal_expansion(), 1.0)),
        );

        widget::Widget::layout(second_pass, tree, renderer, &new_limits);
    }
}

pub fn horizontal_expansion() -> f32 {
    1.0
}
