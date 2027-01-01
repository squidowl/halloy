use data::user::Nick;

use crate::buffer::message_focus::FocusDirection;

#[derive(Debug, Clone, PartialEq)]
pub enum Control {
    Mention(Nick),
    Reply,
    Input,
    CancelUploads,
    Upload,
}

impl Control {
    fn is_right(&self) -> bool {
        matches!(self, Self::Reply | Self::CancelUploads | Self::Upload)
    }
}

pub struct Rows([Vec<Control>; 2]);

impl Rows {
    pub fn new(draft_bar: Vec<Control>, input: Vec<Control>) -> Self {
        Self([draft_bar, input])
    }

    pub fn contains(&self, control: &Control) -> bool {
        self.0.iter().any(|row| row.contains(control))
    }
}

#[derive(Debug, Clone, Default)]
pub struct Manager {
    focused: Option<Control>,
}

impl Manager {
    pub fn focused(&self) -> Option<&Control> {
        self.focused.as_ref()
    }

    pub fn is(&self, control: &Control) -> bool {
        self.focused.as_ref() == Some(control)
    }

    pub fn is_focused(&self) -> bool {
        self.focused.is_some()
    }

    pub fn clear(&mut self) -> bool {
        self.focused.take().is_some()
    }

    pub fn take(&mut self) -> Option<Control> {
        self.focused.take()
    }

    /// returns false when `control` is the input
    pub fn focus(&mut self, control: Control) -> bool {
        self.focused = (control != Control::Input).then_some(control);

        self.focused.is_some()
    }

    pub fn navigate(
        &self,
        rows: &Rows,
        direction: FocusDirection,
    ) -> Option<Control> {
        let from = self.focused.as_ref().unwrap_or(&Control::Input);
        let rows = &rows.0;

        let Some((row, index)) =
            rows.iter().enumerate().find_map(|(row, controls)| {
                controls
                    .iter()
                    .position(|control| control == from)
                    .map(|index| (row, index))
            })
        else {
            return Some(Control::Input);
        };

        let same_end = |controls: &[Control]| {
            if from.is_right() {
                controls.iter().rev().find(|control| control.is_right())
            } else {
                controls.iter().find(|control| !control.is_right())
            }
            .cloned()
        };

        match (direction, row) {
            (FocusDirection::Left, _) => {
                Some(rows[row][index.saturating_sub(1)].clone())
            }
            (FocusDirection::Right, _) => {
                Some(rows[row][(index + 1).min(rows[row].len() - 1)].clone())
            }
            (FocusDirection::Up, 0) => None,
            // the input spans the row, so any control above it will do
            (FocusDirection::Up, _) if *from == Control::Input => {
                same_end(&rows[0]).or_else(|| rows[0].first().cloned())
            }
            (FocusDirection::Up, _) => same_end(&rows[0]),
            (FocusDirection::Down, 0) => {
                same_end(&rows[1]).or(Some(Control::Input))
            }
            (FocusDirection::Down, _) => Some(Control::Input),
        }
    }

    pub fn refocus(
        &mut self,
        removed: &Control,
        before: &[Control],
        after: &[Control],
    ) -> bool {
        self.focused = before
            .iter()
            .position(|control| control == removed)
            .and_then(|position| after.get(position).or_else(|| after.last()))
            .cloned();

        self.focused.is_some()
    }
}
