#[cfg(not(target_os = "macos"))]
use futures::stream::BoxStream;
#[cfg(not(target_os = "macos"))]
use iced::advanced::subscription::{self, Hasher};
#[cfg(not(target_os = "macos"))]
use iced::{self, Subscription};

#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "macos")]
pub use macos::listen;

#[cfg(not(target_os = "macos"))]
pub fn listen() -> Subscription<String> {
    struct Listener;

    impl subscription::Recipe for Listener {
        type Output = String;

        fn hash(&self, state: &mut Hasher) {
            use std::hash::Hash;

            struct Marker;
            std::any::TypeId::of::<Marker>().hash(state);
        }

        fn stream(
            self: Box<Self>,
            _input: subscription::EventStream,
        ) -> BoxStream<'static, Self::Output> {
            ipc::listen()
        }
    }

    subscription::from_recipe(Listener)
}
