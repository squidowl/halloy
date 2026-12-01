use futures::channel::mpsc;
use futures::{SinkExt, StreamExt};
use iced::Subscription;
use objc2::rc::Retained;
use objc2::{AllocAnyThread as _, DeclaredClass, define_class, msg_send, sel};
use objc2_foundation::{NSAppleEventDescriptor, NSAppleEventManager, NSObject};

const INTERNET_EVENT_CLASS: u32 = u32::from_be_bytes(*b"GURL");
const AE_GET_URL: u32 = u32::from_be_bytes(*b"GURL");
const KEY_DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");

struct Ivars {
    sender: mpsc::UnboundedSender<String>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements and the ivars are Send.
    #[unsafe(super(NSObject))]
    #[name = "HalloyUrlHandler"]
    // An instance variable (ivar) is a variable that exists and holds its
    // value for the life of the NSObject.
    #[ivars = Ivars]
    struct Observer;

    impl Observer {
        #[unsafe(method(handleGetUrl:withReplyEvent:))]
        fn handle_get_url(
            &self,
            event: &NSAppleEventDescriptor,
            _reply: &NSAppleEventDescriptor,
        ) {
            if let Some(url) = event
                .paramDescriptorForKeyword(KEY_DIRECT_OBJECT)
                .and_then(|descriptor| descriptor.stringValue())
            {
                let _ = self.ivars().sender.unbounded_send(url.to_string());
            }
        }
    }
);

impl Observer {
    fn new(sender: mpsc::UnboundedSender<String>) -> Retained<Self> {
        let handler = Self::alloc().set_ivars(Ivars { sender });

        // SAFETY: The observer is allocated and its ivars have been initialized.
        unsafe { msg_send![super(handler), init] }
    }

    fn unregister(&self) {
        NSAppleEventManager::sharedAppleEventManager()
            .removeEventHandlerForEventClass_andEventID(
                INTERNET_EVENT_CLASS,
                AE_GET_URL,
            );
    }
}

struct Registration(Retained<Observer>);

impl Registration {
    fn new(sender: mpsc::UnboundedSender<String>) -> Self {
        let handler = Observer::new(sender);

        // SAFETY: The selector is implemented with the Apple Event handler,
        // and remains alive until the registration is dropped.
        unsafe {
            NSAppleEventManager::sharedAppleEventManager()
                .setEventHandler_andSelector_forEventClass_andEventID(
                    &handler,
                    sel!(handleGetUrl:withReplyEvent:),
                    INTERNET_EVENT_CLASS,
                    AE_GET_URL,
                );
        }

        Self(handler)
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.0.unregister();
    }
}

pub fn listen() -> Subscription<String> {
    Subscription::run(|| {
        iced::stream::channel(10, async |mut output| {
            let (sender, mut receiver) = mpsc::unbounded();
            let _registration = Registration::new(sender);

            while let Some(url) = receiver.next().await {
                if output.send(url).await.is_err() {
                    break;
                }
            }
        })
    })
}
