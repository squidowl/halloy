use std::sync::{OnceLock, mpsc};
use std::time::{Duration, Instant};
use std::{env, mem, panic, thread};

use data::config;
pub use data::log::{Error, Record};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};
use log::Log;
use tokio::sync::mpsc as tokio_mpsc;
use tokio_stream::wrappers::ReceiverStream;

static FILE_LEVEL: OnceLock<log::LevelFilter> = OnceLock::new();

fn env_rust_log() -> Option<log::Level> {
    env::var("RUST_LOG")
        .ok()
        .as_deref()
        .and_then(|rust_log| str::parse::<log::Level>(rust_log).ok())
}

pub fn setup(
    config: config::Logs,
) -> Result<ReceiverStream<Vec<Record>>, Error> {
    let env_rust_log = env_rust_log();
    let pane_level = log::LevelFilter::from(config.pane_level.clone());

    let file_sink = file_dispatch(config, env_rust_log);

    let (pane_sink, pane_receiver) = pane_dispatch(env_rust_log);

    let mut dispatch = fern::Dispatch::new().chain(pane_sink);

    if let Some(file_sink) = file_sink {
        dispatch = dispatch.chain(file_sink);
    }

    dispatch.apply()?;

    update_max_level(pane_level);

    let default_hook = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        log::error!(target: "panic", "{info}");
        log::logger().flush();
        default_hook(info);
    }));

    Ok(pane_receiver)
}

pub fn update_max_level(pane_level: log::LevelFilter) {
    let pane_level = env_rust_log()
        .map_or(pane_level, |env| pane_level.min(env.to_level_filter()));
    let file_level = FILE_LEVEL.get().copied().unwrap_or(log::LevelFilter::Off);

    log::set_max_level(file_level.max(pane_level));
}

fn file_dispatch(
    config: config::Logs,
    env_rust_log: Option<log::Level>,
) -> Option<fern::Dispatch> {
    data::log::clear(config.max_file_count.saturating_sub(1));

    if config.max_file_count == 0 {
        return None;
    }

    data::log::file(config.file_timestamp).ok().map(|log_file| {
        let file_level_filter = env_rust_log.map_or_else(
            || log::LevelFilter::from(config.file_level),
            |env| env.to_level_filter(),
        );
        let _ = FILE_LEVEL.set(file_level_filter);

        fern::Dispatch::new()
            .format(move |out, message, record| {
                let zoned = match config.file_timestamp {
                    config::logs::Timestamp::Local => ZonedDateTime::now(),
                    config::logs::Timestamp::Utc => {
                        ZonedDateTime::now().with_time_zone(TimeZone::UTC)
                    }
                };
                let timestamp = ZonedDateTime::strftime(&zoned, "%H:%M:%S%.3f");

                if message
                    .as_str()
                    .is_none_or(|message| message.contains('\n'))
                {
                    let formatted_message = format!("{message}");

                    let message = if formatted_message.contains('\n') {
                        let mut lines = formatted_message.lines();

                        let mut message =
                            lines.next().unwrap_or_default().to_string();

                        for line in lines {
                            message = format!(
                                "{message}\n{}{line}",
                                if line.is_empty() {
                                    ""
                                } else {
                                    // Indent width of format!("{} {:5} -- ", timestamp, record.level())
                                    "                      "
                                }
                            );
                        }

                        message
                    } else {
                        formatted_message
                    };

                    out.finish(format_args!(
                        "{} {:>5} -- {}",
                        timestamp,
                        record.level(),
                        message
                    ));

                    return;
                }

                out.finish(format_args!(
                    "{} {:>5} -- {}",
                    timestamp,
                    record.level(),
                    message
                ));
            })
            .chain(log_file)
            .level(log::LevelFilter::Off)
            .level_for("panic", log::LevelFilter::Error.min(file_level_filter))
            .level_for(
                "iced_wgpu",
                log::LevelFilter::Info.min(file_level_filter),
            )
            .level_for("data", file_level_filter)
            .level_for("ipc", file_level_filter)
            .level_for("irc::connection::tls", file_level_filter)
            .level_for("halloy", file_level_filter)
    })
}

fn pane_dispatch(
    env_rust_log: Option<log::Level>,
) -> (fern::Dispatch, ReceiverStream<Vec<Record>>) {
    // Set filter to trace in order to perform filtering when receiving for logs
    // pane so that filter-level can be changed without restarting the
    // application
    let channel_level_filter = env_rust_log
        .map_or(log::LevelFilter::Trace, |env| env.to_level_filter());

    let (channel_sink, receiver) = channel_logger();

    (
        fern::Dispatch::new()
            .chain(channel_sink)
            .level(log::LevelFilter::Off)
            .level_for(
                "panic",
                log::LevelFilter::Error.min(channel_level_filter),
            )
            .level_for(
                "iced_wgpu",
                log::LevelFilter::Info.min(channel_level_filter),
            )
            .level_for("data", channel_level_filter)
            .level_for("ipc", channel_level_filter)
            .level_for("irc::connection::tls", channel_level_filter)
            .level_for("halloy", channel_level_filter),
        receiver,
    )
}

fn channel_logger() -> (Box<dyn Log>, ReceiverStream<Vec<Record>>) {
    struct Sink {
        sender: mpsc::Sender<Record>,
    }

    impl Log for Sink {
        fn enabled(&self, _metadata: &::log::Metadata) -> bool {
            true
        }

        fn log(&self, record: &::log::Record) {
            let _ = self.sender.send(Record {
                timestamp: Timestamp::now(),
                level: record.level().into(),
                message: format!("{}", record.args()),
            });
        }

        fn flush(&self) {}
    }

    let (log_sender, log_receiver) = mpsc::channel();
    let (async_sender, async_receiver) = tokio_mpsc::channel(1);

    thread::spawn(move || {
        const BATCH_SIZE: usize = 25;
        const BATCH_TIMEOUT: Duration = Duration::from_millis(250);

        let mut batch = Vec::with_capacity(BATCH_SIZE);
        let mut timeout = Instant::now();

        loop {
            match log_receiver.recv_timeout(BATCH_TIMEOUT) {
                Ok(log) => {
                    if batch.is_empty() {
                        timeout = Instant::now();
                    }
                    batch.push(log);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    if !batch.is_empty() {
                        let _ =
                            async_sender.blocking_send(mem::take(&mut batch));
                    }
                    break;
                }
            }

            if (batch.len() >= BATCH_SIZE
                || (!batch.is_empty() && timeout.elapsed() >= BATCH_TIMEOUT))
                && async_sender
                    .blocking_send(mem::replace(
                        &mut batch,
                        Vec::with_capacity(BATCH_SIZE),
                    ))
                    .is_err()
            {
                break;
            }
        }
    });

    (
        Box::new(Sink { sender: log_sender }),
        ReceiverStream::new(async_receiver),
    )
}
