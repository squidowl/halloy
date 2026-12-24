use std::time::Duration;

use data::config::{Font, Runtime};
use iced::widget::text::Wrapping;
use iced::widget::{
    Space, button, center, column, container, image, row, rule, text,
};
use iced::{Length, Task, Widget, alignment, clipboard};
use tokio::time;

use super::Message as ModalMessage;
use crate::widget::{self, Renderer};
use crate::{Theme, font, icon, theme};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Version,
    Commit,
    GpuBackend,
    GpuAdapter,
    Vsync,
    Antialiasing,
    All,
    Mail,
}

#[derive(Debug, Clone)]
pub enum Action {
    Copy(Field, String),
    Clear(Field),
    SystemInformation(iced::system::Information),
}

#[derive(Debug, Clone)]
pub struct About {
    logo: image::Handle,
    version: String,
    commit: String,
    system_information: Option<iced::system::Information>,
    runtime: Runtime,
    copied: Option<Field>,
}

impl About {
    pub fn new(
        version: String,
        commit: String,
        system_information: Option<iced::system::Information>,
        runtime: Runtime,
    ) -> Self {
        let logo_bytes = include_bytes!("../../assets/logo-256.png").to_vec();
        let logo = image::Handle::from_bytes(logo_bytes);

        Self {
            logo,
            version,
            commit,
            system_information,
            runtime,
            copied: None,
        }
    }

    pub fn update(&mut self, action: Action) -> Task<ModalMessage> {
        match action {
            Action::SystemInformation(information) => {
                self.system_information = Some(information);

                Task::none()
            }
            Action::Copy(field, value) => {
                self.copied = Some(field);

                Task::batch(vec![
                    clipboard::write(value).discard(),
                    Task::perform(
                        async move {
                            time::sleep(Duration::from_secs(1)).await;
                            field
                        },
                        |field| ModalMessage::About(Action::Clear(field)),
                    ),
                ])
            }
            Action::Clear(field) => {
                if self.copied == Some(field) {
                    self.copied = None;
                }

                Task::none()
            }
        }
    }

    pub fn view<'a>(
        &'a self,
        font_config: &Font,
        theme: &'a Theme,
    ) -> impl Widget<ModalMessage, Theme, Renderer> + 'a {
        let logo = image(self.logo.clone()).width(128);

        let gpu_backend = self
            .system_information
            .as_ref()
            .map(|info| info.graphics_backend.trim())
            .filter(|backend| !backend.is_empty())
            .unwrap_or("Unknown");

        let gpu_adapter = self
            .system_information
            .as_ref()
            .map(|info| info.graphics_adapter.trim())
            .filter(|adapter| !adapter.is_empty())
            .unwrap_or("Unknown");

        let vsync = if self.runtime.vsync {
            "Enabled"
        } else {
            "Disabled"
        };

        let antialiasing = if self.runtime.antialiasing {
            "Enabled"
        } else {
            "Disabled"
        };

        let item = |label: &'a str, value: &'a str, field: Field| {
            let icon = if self.copied == Some(field) {
                icon::checkmark().style(theme::text::success)
            } else {
                icon::copy().style(theme::text::secondary)
            };

            let message =
                ModalMessage::About(Action::Copy(field, value.to_string()));

            row![
                button(
                    row![
                        text(label).style(theme::text::secondary).font_maybe(
                            theme::font_style::secondary(theme).map(font::get)
                        ),
                        text(value)
                            .style(theme::text::primary)
                            .font_maybe(
                                theme::font_style::primary(theme)
                                    .map(font::get)
                            )
                            .width(Length::Fill)
                            .wrapping(Wrapping::WordOrGlyph)
                            .align_x(iced::widget::text::Alignment::Right)
                    ]
                    .width(Length::Fill)
                )
                .on_press(message.clone())
                .style(theme::button::bare),
                Space::new().width(4),
                button(center(icon))
                    .width(22)
                    .height(22)
                    .padding(2)
                    .style(move |theme, status| {
                        theme::button::secondary(theme, status, false)
                    })
                    .on_press(message),
            ]
            .width(Length::Fill)
            .align_y(iced::Alignment::Center)
        };

        let copy_all_payload = format!(
            "Version: {}\nCommit: {}\nGPU Backend: {}\nGPU Adapter: {}\nVSync: {}\nAntialiasing: {}",
            self.version,
            self.commit,
            gpu_backend,
            gpu_adapter,
            vsync,
            antialiasing
        );

        let copy_all_content = if self.copied == Some(Field::All) {
            container(
                row![
                    text("Copied"),
                    Space::new().width(6),
                    icon::checkmark().style(theme::text::success)
                ]
                .align_y(iced::Alignment::Center),
            )
            .align_x(alignment::Horizontal::Center)
            .width(Length::Fill)
            .boxed()
        } else {
            container(text("Copy all"))
                .align_x(alignment::Horizontal::Center)
                .width(Length::Fill)
                .boxed()
        };

        let copy_all = button(copy_all_content)
            .padding(5)
            .width(widget::modal::button_width(font_config))
            .style(|theme, status| {
                theme::button::secondary(theme, status, false)
            })
            .on_press(ModalMessage::About(Action::Copy(
                Field::All,
                copy_all_payload,
            )));

        let close = button(
            container(text("Close"))
                .align_x(alignment::Horizontal::Center)
                .width(Length::Fill),
        )
        .padding(5)
        .width(widget::modal::button_width(font_config))
        .style(|theme, status| theme::button::secondary(theme, status, false))
        .on_press(ModalMessage::Cancel);

        let content = column![
            logo,
            column![
                item("Version", &self.version, Field::Version),
                item("Commit", &self.commit, Field::Commit),
                item("GPU Backend", gpu_backend, Field::GpuBackend),
                item("GPU Adapter", gpu_adapter, Field::GpuAdapter),
                item("VSync", vsync, Field::Vsync),
                item("Antialiasing", antialiasing, Field::Antialiasing),
                container(rule::horizontal(1))
                    .padding([6, 0])
                    .width(Length::Fill),
                item("Contact", data::environment::EMAIL, Field::Mail),
            ],
            column![copy_all, close]
                .spacing(8)
                .align_x(iced::Alignment::Center),
        ]
        .spacing(20)
        .align_x(iced::Alignment::Center);

        widget::modal::container(content, font_config)
            .style(theme::container::tooltip)
    }
}
