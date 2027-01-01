//! Application daemon library.

use ::clap::{Args, Parser};
use ::color_eyre::{Section, eyre::eyre};
use ::katalog_lib::ipc::{Dispatcher, Message};

/// Daemon responsible for starting games.
#[derive(Debug, Parser)]
pub struct Cli {
    /// Deamon args.
    #[command(flatten)]
    pub args: RunDaemon,
}

mod children;
mod run;

/// Run application daemon.
#[derive(Debug, Args)]
pub struct RunDaemon {}

impl RunDaemon {
    /// Run daemon.
    ///
    /// # Errors
    /// If the daemon cannot be ran.
    pub fn run(self) -> ::color_eyre::Result<!> {
        let xdg = ::xdg::BaseDirectories::with_prefix("spel-katalog");
        let path = xdg
            .place_runtime_file("spel-katalog-daemon-ipc.sock")
            .map_err(|err| {
                eyre!("could not get runtime directory for `spel-katalog`").error(err)
            })?;

        let (listen, _) = Dispatcher::builder()
            .handler(|r| {
                r.static_key(b"run")
                    .fallible("run.err")
                    .handler(async |message| -> ::color_eyre::Result<_> {
                        Message {
                            key: "run.response",
                            body: run::run(message.body_deserialized()?).await?,
                        }
                        .serialized()
                        .map_err(|err| eyre!(err))
                    })
                    .key("children")
                    .fallible("children.err")
                    .handler(async |_| -> ::color_eyre::Result<_> {
                        Message {
                            key: "children.response",
                            body: children::children().await?,
                        }
                        .serialized()
                        .map_err(|err| eyre!(err))
                    })
                    .fallback()
                    .handler(async |message| ::log::warn!("unknown message\n{message:#?}"))
            })
            .finish()
            .listen_at(&path);

        ::smol::block_on(listen).map_err(|err| eyre!("listener at {path:?} stopped").error(err))
    }
}
