//! Layout helpers for chat-style message bubbles.
//!
//! A bubble is as wide as its widest element, and timestamps sit at its right
//! edge. Regular columns and rows can't express that: elements which fill a
//! shrinking parent are only given the width of their non-filling siblings.

use iced::advanced::widget::{self, Operation, Tree};
use iced::advanced::{Layout, Shell, layout, overlay, renderer};
use iced::widget::{column, container};
use iced::{
    Color, Event, Length, Padding, Rectangle, Size, Vector, Widget, border,
    mouse, padding,
};

use super::{Element, Renderer};
use crate::Theme;

/// Width at which long messages wrap.
const MAX_WIDTH: f32 = 900.0;
/// Space that is always kept free on the side opposite to the bubble.
const OPPOSITE_MARGIN: f32 = 48.0;
/// Space below each bubble.
pub(crate) const SPACING: f32 = 3.0;
/// Additional space above the first bubble of a group.
const GROUP_SPACING: f32 = 5.0;
const TRAILING_SPACING: f32 = 12.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// Messages of other users, on the left
    Other,
    /// Our own messages, on the right
    Own,
}

/// Wraps a `message` in a bubble, with an optional reply preview rendered
/// above it, outside of the bubble. Bubbles that continue a group, i.e.
/// follow another one of the same user, are placed close to the previous one.
pub fn bubble<'a, Message: 'a>(
    side: Side,
    continues_group: bool,
    reply: Option<Element<'a, Message>>,
    reactions: Option<Element<'a, Message>>,
    message: impl Widget<Message, Theme, Renderer> + 'a,
) -> Element<'a, Message> {
    let bubble = container(message)
        .width(Length::Shrink.max(MAX_WIDTH))
        .padding([4, 10])
        .style(move |theme| style(theme, side));

    let (align, margin) = match side {
        Side::Other => (
            iced::alignment::Horizontal::Left,
            padding::right(OPPOSITE_MARGIN),
        ),
        Side::Own => (
            iced::alignment::Horizontal::Right,
            padding::left(OPPOSITE_MARGIN),
        ),
    };

    let content = match (reply, reactions) {
        (None, None) => bubble.boxed(),
        (reply, reactions) => {
            // Reactions hang under the bubble's right edge: the stack
            // measures the bubble first and gives the reactions row its
            // width, where a filling container right-aligns the row —
            // for both sides, so the anchor never flips.
            let under = match reactions {
                Some(reactions) => stack_measured(
                    vec![
                        bubble.boxed(),
                        container(reactions)
                            .width(Length::Fill)
                            .align_x(iced::alignment::Horizontal::Right)
                            .boxed(),
                    ],
                    SPACING,
                ),
                None => bubble.boxed(),
            };

            match reply {
                Some(reply) => column![reply, under]
                    .spacing(SPACING)
                    .align_x(align)
                    .boxed(),
                None => under,
            }
        }
    };

    container(content)
        .width(Length::Fill)
        .align_x(align)
        .padding(Padding {
            top: if continues_group { 0.0 } else { GROUP_SPACING },
            bottom: SPACING,
            ..margin
        })
        .boxed()
}

fn style(theme: &Theme, side: Side) -> container::Style {
    let styles = theme.styles();
    let background = styles.buffer.background;

    let (tint, amount) = match side {
        Side::Other => (styles.buffer.selection, 0.5),
        Side::Own => (styles.text.tertiary.color, 0.2),
    };

    let mix = |amount: f32| Color {
        r: background.r + (tint.r - background.r) * amount,
        g: background.g + (tint.g - background.g) * amount,
        b: background.b + (tint.b - background.b) * amount,
        a: background.a,
    };

    // Dedicated theme colors take precedence. The tint mix is only a
    // fallback for themes that don't define them; it's not guaranteed
    // to be readable everywhere.
    let color = match side {
        Side::Other => styles.buffer.bubble,
        Side::Own => styles.buffer.bubble_self,
    };

    let (fill, border) = match color {
        Some(fill) => {
            // Derive a subtle outline from the fill color; the plain
            // fallback differentiates via a stronger tint instead.
            let border = Color {
                r: fill.r + (background.r - fill.r) * 0.3,
                g: fill.g + (background.g - fill.g) * 0.3,
                b: fill.b + (background.b - fill.b) * 0.3,
                a: fill.a,
            };

            (fill, border)
        }
        None => (mix(amount), mix(amount * 1.6)),
    };

    container::Style {
        background: Some(fill.into()),
        border: border::rounded(8).width(1).color(border),
        ..Default::default()
    }
}

/// Stacks `children` vertically and gives each the width of the widest.
pub fn stack<'a, Message: 'a>(
    children: Vec<Element<'a, Message>>,
    spacing: f32,
) -> Element<'a, Message> {
    Bubble {
        children,
        arrangement: Arrangement::Stack { spacing },
    }
    .boxed()
}

/// Like [`stack`], but the children are measured with width compression
/// forced on: filling children (a right-aligned reaction row) report
/// their intrinsic width instead of inflating the stack to the full
/// available width.
pub fn stack_measured<'a, Message: 'a>(
    children: Vec<Element<'a, Message>>,
    spacing: f32,
) -> Element<'a, Message> {
    Bubble {
        children,
        arrangement: Arrangement::StackMeasured { spacing },
    }
    .boxed()
}

/// Places `trailing` at the right edge, next to `content`.
pub fn with_trailing<'a, Message: 'a>(
    content: Element<'a, Message>,
    trailing: Element<'a, Message>,
) -> Element<'a, Message> {
    Bubble {
        children: vec![content, trailing],
        arrangement: Arrangement::Trailing,
    }
    .boxed()
}

enum Arrangement {
    Stack { spacing: f32 },
    StackMeasured { spacing: f32 },
    Trailing,
}

struct Bubble<'a, Message> {
    children: Vec<Element<'a, Message>>,
    arrangement: Arrangement,
}

impl<Message> widget::Meta for Bubble<'_, Message> {}

impl<Message> iced::advanced::Widget<Message, Theme, Renderer>
    for Bubble<'_, Message>
{
    fn diff(&mut self, tree: &mut Tree) {
        tree.diff_children(&mut self.children);
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fit)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) {
        let compress = limits.compression.width;
        let limits_for = |width: f32, compress: bool| {
            layout::Limits::with_flags(
                Size::ZERO,
                Size::new(width, limits.max.height),
                Size::new(compress, limits.compression.height),
                Size::new(false, limits.infinite.height),
            )
        };

        tree.size = match self.arrangement {
            Arrangement::Stack { spacing }
            | Arrangement::StackMeasured { spacing } => {
                // Measure the widest child first if our width is up to
                // us, or when compression is forced on (filling children
                // then report their intrinsic width).
                let force_measure = matches!(
                    self.arrangement,
                    Arrangement::StackMeasured { .. }
                );
                let width = if compress || force_measure {
                    let limits = limits_for(limits.max.width, true);

                    self.children
                        .iter_mut()
                        .zip(&mut tree.children)
                        .map(|(child, tree)| {
                            child.layout(tree, renderer, &limits);
                            tree.size.width
                        })
                        .fold(0.0, f32::max)
                        .ceil()
                        .min(limits.max.width)
                } else {
                    limits.max.width
                };

                let limits = limits_for(width, false);
                let mut height = 0.0;

                for (i, (child, tree)) in
                    self.children.iter_mut().zip(&mut tree.children).enumerate()
                {
                    if i > 0 {
                        height += spacing;
                    }

                    child.layout(tree, renderer, &limits);
                    tree.translation = Vector::new(0.0, height);
                    height += tree.size.height;
                }

                Size::new(width, height)
            }
            Arrangement::Trailing => {
                let [content, trailing] = self.children.as_mut_slice() else {
                    return;
                };
                let [content_tree, trailing_tree] =
                    tree.children.as_mut_slice()
                else {
                    return;
                };

                // Trailing goes first, so that it's never squeezed
                trailing.layout(
                    trailing_tree,
                    renderer,
                    &limits_for(limits.max.width, true),
                );
                let reserved = trailing_tree.size.width + TRAILING_SPACING;

                content.layout(
                    content_tree,
                    renderer,
                    &limits_for(
                        (limits.max.width - reserved).max(0.0),
                        compress,
                    ),
                );

                let width = if compress {
                    (content_tree.size.width + reserved).min(limits.max.width)
                } else {
                    limits.max.width
                };

                let height =
                    content_tree.size.height.max(trailing_tree.size.height);

                content_tree.translation = Vector::ZERO;
                // Bottom-aligned, so that on multiline messages the
                // timestamp sits at the end of the message.
                trailing_tree.translation = Vector::new(
                    width - trailing_tree.size.width,
                    height - trailing_tree.size.height,
                );

                Size::new(width, height)
            }
        };
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout,
        viewport: &Rectangle,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        operation.container(None, layout.bounds(), viewport);
        operation.traverse(&mut |operation| {
            for (child, (layout, tree)) in self
                .children
                .iter_mut()
                .zip(layout.iter_mut(&mut tree.children))
            {
                child.operate(tree, layout, viewport, renderer, operation);
            }
        });
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        for (child, (layout, tree)) in self
            .children
            .iter_mut()
            .zip(layout.iter_mut(&mut tree.children))
        {
            child
                .update(tree, event, layout, cursor, renderer, shell, viewport);
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.children
            .iter()
            .zip(layout.iter(&tree.children))
            .map(|(child, (layout, tree))| {
                child
                    .mouse_interaction(tree, layout, cursor, viewport, renderer)
            })
            .max()
            .unwrap_or_default()
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        for (child, (layout, tree)) in self
            .children
            .iter()
            .zip(layout.iter(&tree.children))
            .filter(|(_, (layout, _))| layout.bounds().intersects(viewport))
        {
            child.draw(tree, renderer, theme, style, layout, cursor, viewport);
        }
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
        window: Size,
    ) -> Vec<overlay::Element<'b, Message, Theme, Renderer>> {
        overlay::from_children(
            &mut self.children,
            tree,
            layout,
            renderer,
            viewport,
            translation,
            window,
        )
    }
}
