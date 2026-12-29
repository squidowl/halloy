use std::path::PathBuf;

use data::{Config, file_transfer};
use iced::widget::{
    Scrollable, button, center, column, container, scrollable, text,
};
use iced::{ContentFit, Length, Task, Widget};

use crate::widget::{Renderer, Text};
use crate::{Theme, font, icon, theme};

#[derive(Debug, Clone)]
pub enum Message {
    Approve(file_transfer::Id),
    SavePathSelected(file_transfer::Id, Option<PathBuf>),
    Clear(file_transfer::Id),
}

pub fn view<'a>(
    _state: &FileTransfers,
    file_transfers: &'a file_transfer::Manager,
    config: &'a Config,
    theme: &'a Theme,
) -> impl Widget<Message, Theme, Renderer> + 'a {
    if file_transfers.is_empty() {
        return center(container(
            column![
                icon::file_transfer()
                    .width(Length::Shrink)
                    .content_fit(ContentFit::Contain)
                    .height(theme::TEXT_SIZE + 3.0)
                    .style(theme::text::secondary),
                text("No transfers found")
                    .style(theme::text::secondary)
                    .font_maybe(
                        theme::font_style::secondary(theme).map(font::get)
                    ),
            ]
            .spacing(8)
            .align_x(iced::Alignment::Center),
        ))
        .boxed();
    }

    let column =
        column(file_transfers.list().enumerate().map(|(idx, transfer)| {
            container(transfer_row::view(transfer, idx, theme)).boxed()
        }))
        .spacing(1)
        .padding([0, 2]);

    container(
        Scrollable::new(column)
            .direction(scrollable::Direction::Vertical(
                scrollable::Scrollbar::new().width(1).scroller_width(1),
            ))
            .style(theme::scrollable::hidden)
            .smooth_scroll(config.runtime.smooth_scrolling),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .boxed()
}

#[derive(Debug, Default, Clone)]
pub struct FileTransfers;

impl FileTransfers {
    pub fn new() -> Self {
        FileTransfers
    }

    pub fn update(
        &mut self,
        message: Message,
        file_transfers: &mut file_transfer::Manager,
        config: &Config,
    ) -> Task<Message> {
        match message {
            Message::Approve(id) => {
                if let Some(transfer) = file_transfers.get(&id).cloned() {
                    match &config.file_transfer.save_directory {
                        Some(save_directory) => {
                            let file_save_directory =
                                file_transfer::receive_save_path(
                                    save_directory,
                                    &transfer.filename,
                                );
                            return Task::done(Message::SavePathSelected(
                                id,
                                Some(file_save_directory),
                            ));
                        }
                        None => {
                            let sanitized_filename =
                                file_transfer::sanitize_filename(
                                    &transfer.filename,
                                );

                            return Task::perform(
                                async move {
                                    rfd::AsyncFileDialog::new()
                                        .set_file_name(sanitized_filename)
                                        .save_file()
                                        .await
                                        .map(|handle| {
                                            handle.path().to_path_buf()
                                        })
                                },
                                move |path| Message::SavePathSelected(id, path),
                            );
                        }
                    }
                }
            }
            Message::SavePathSelected(id, path) => {
                if let Some(path) = path {
                    file_transfers.approve(&id, path);
                }
            }
            Message::Clear(id) => {
                file_transfers.remove(&id);
            }
        }

        Task::none()
    }
}

mod transfer_row {
    use bytesize::ByteSize;
    use data::file_transfer::{self, FileTransfer};
    use iced::widget::{column, container, progress_bar, row, text};
    use iced::{Length, Widget, alignment, padding};
    use jiff::SignedDuration;

    use super::Message;
    use crate::buffer::file_transfers::row_button;
    use crate::widget::Renderer;
    use crate::{Theme, font, icon, theme};

    pub fn view<'a>(
        transfer: &FileTransfer,
        idx: usize,
        theme: &'a Theme,
    ) -> impl Widget<Message, Theme, Renderer> + 'a {
        let status = match &transfer.status {
            file_transfer::Status::PendingApproval
            | file_transfer::Status::PendingReverseConfirmation => {
                match &transfer.direction {
                    file_transfer::Direction::Sent => container(
                        text(format!(
                            "Transfer to {}. Waiting for them to accept.",
                            transfer.remote_user.nickname()
                        ))
                        .style(theme::text::secondary)
                        .font_maybe(
                            theme::font_style::secondary(theme).map(font::get),
                        ),
                    )
                    .boxed(),
                    file_transfer::Direction::Received => container(
                        text(format!(
                            "Transfer from {}. Accept to begin.",
                            transfer.remote_user.nickname()
                        ))
                        .style(theme::text::secondary)
                        .font_maybe(
                            theme::font_style::secondary(theme).map(font::get),
                        ),
                    )
                    .boxed(),
                }
            }
            file_transfer::Status::Queued => {
                let direction = match transfer.direction {
                    file_transfer::Direction::Sent => "to",
                    file_transfer::Direction::Received => "from",
                };

                container(
                    text(format!(
                        "Transfer {} {}. Waiting for open port.",
                        direction,
                        transfer.remote_user.nickname(),
                    ))
                    .style(theme::text::secondary)
                    .font_maybe(
                        theme::font_style::secondary(theme).map(font::get),
                    ),
                )
                .boxed()
            }
            file_transfer::Status::Ready => {
                let direction = match transfer.direction {
                    file_transfer::Direction::Sent => "to",
                    file_transfer::Direction::Received => "from",
                };

                container(
                    text(format!(
                        "Transfer {} {}. Waiting for remote user to connect.",
                        direction,
                        transfer.remote_user.nickname()
                    ))
                    .style(theme::text::secondary)
                    .font_maybe(
                        theme::font_style::secondary(theme).map(font::get),
                    ),
                )
                .boxed()
            }
            file_transfer::Status::Active {
                transferred,
                elapsed,
            } => {
                let transfer_speed_and_remaining_time =
                    if elapsed.as_secs() == 0 {
                        String::default()
                    } else {
                        let bytes_per_second = *transferred / elapsed.as_secs();
                        let transfer_speed = ByteSize::b(bytes_per_second);

                        let remaining_bytes =
                            transfer.size.saturating_sub(*transferred);
                        let remaining_time = if let Some(estimated_seconds) =
                            remaining_bytes.checked_div(bytes_per_second)
                        {
                            let time_left = SignedDuration::from_secs(
                                i64::try_from(estimated_seconds)
                                    .unwrap_or(i64::MAX),
                            );

                            format!("| {time_left:#}")
                        } else {
                            String::default()
                        };

                        format!("({transfer_speed}/s) {remaining_time}")
                    };

                let transferred = ByteSize::b(*transferred);
                let file_size = ByteSize::b(transfer.size);

                let progress_bar = container(progress_bar(
                    0.0..=1.0,
                    transfer.progress() as f32,
                ))
                .padding([4, 0])
                .height(11);

                container(
                    column![
                        text(format!(
                            "{transferred} of {file_size} {transfer_speed_and_remaining_time}"
                        ))
                        .style(theme::text::secondary)
                        .font_maybe(theme::font_style::secondary(theme).map(font::get)),
                        progress_bar
                    ]
                    .spacing(0),
                ).boxed()
            }
            file_transfer::Status::Completed { elapsed, sha256 } => {
                let elapsed = SignedDuration::from_secs(
                    i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX),
                );

                let direction = match transfer.direction {
                    file_transfer::Direction::Sent => "to",
                    file_transfer::Direction::Received => "from",
                };

                container(
                    text(format!(
                        "Completed {} {} in {elapsed:#}. sha256: {sha256}",
                        direction,
                        transfer.remote_user.nickname(),
                    ))
                    .style(theme::text::secondary)
                    .font_maybe(
                        theme::font_style::secondary(theme).map(font::get),
                    ),
                )
                .boxed()
            }
            file_transfer::Status::Failed { error } => container(
                text(format!("Failed: {error}"))
                    .style(theme::text::error)
                    .font_maybe(theme::font_style::error(theme).map(font::get)),
            )
            .boxed(),
        };

        let file_size = ByteSize::b(transfer.size);
        let filename =
            container(text(format!("{} ({file_size})", transfer.filename)));

        let mut buttons = Vec::new();
        let content = column![filename, status]
            // Add 1 padding to make container odd sized
            // for proper icon centering
            .padding(padding::top(1))
            .width(Length::Fill)
            .spacing(0);

        match &transfer.status {
            file_transfer::Status::PendingApproval => {
                buttons.push(row_button(
                    icon::checkmark(),
                    Message::Approve(transfer.id),
                ));
                buttons.push(row_button(
                    icon::cancel(),
                    Message::Clear(transfer.id),
                ));
            }
            file_transfer::Status::PendingReverseConfirmation
            | file_transfer::Status::Queued
            | file_transfer::Status::Ready => {
                buttons.push(row_button(
                    icon::cancel(),
                    Message::Clear(transfer.id),
                ));
            }
            file_transfer::Status::Active { .. }
            | file_transfer::Status::Completed { .. } => {
                buttons.push(row_button(
                    icon::cancel(),
                    Message::Clear(transfer.id),
                ));
            }
            file_transfer::Status::Failed { .. } => {
                buttons.push(row_button(
                    icon::cancel(),
                    Message::Clear(transfer.id),
                ));
            }
        }

        let buttons = row(buttons).align_y(iced::Alignment::Center).spacing(2);
        let row = row![content, buttons]
            .spacing(6)
            .align_y(iced::Alignment::Center);

        container(row)
            .padding(padding::top(6).bottom(6).right(4).left(8))
            .width(Length::Fill)
            .align_y(alignment::Vertical::Center)
            .style(move |theme| theme::container::table(theme, idx))
    }
}

fn row_button(
    icon: Text,
    message: Message,
) -> impl Widget<Message, Theme, Renderer> {
    button(center(icon))
        .on_press(message)
        .padding(5)
        .width(22)
        .height(22)
        .style(|theme, status| theme::button::secondary(theme, status, false))
}
