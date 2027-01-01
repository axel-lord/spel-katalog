//! Request game be ran.

use ::std::{
    collections::hash_map::Entry,
    ffi::{OsStr, OsString},
    path::Path,
};

use ::iced_runtime::Task;
use ::image::DynamicImage;
use ::spel_katalog_common::status;
use ::spel_katalog_formats::{
    AdditionalConfig, EnvValue, Game, GameId, NativeGameConfig, RunMode, daemon, lutris_config,
};
use ::spel_katalog_run::{
    Callback, dll_overrides, id_channel,
    run_umu::{CommonUmuCtx, LutrisCtx, LutrisUmuCtx},
    sandbox_ro_dirs,
};
use ::spel_katalog_settings::{
    BubblewrapExe, FirejailExe, GamescopeExe, LutrisExe, Network, OnRun, SandboxMode, ShellExe,
    TermCommand, UmuRunExe, UseGamescope, UseWayland, YmlDir,
};
use ::spel_katalog_sink::SinkIdentity;
use ::tap::{Pipe, TapOptional};

use crate::{App, Message, QuickMessage, Safety, oneshot_broadcast::oneshot_broadcast};

#[derive(Debug, ::thiserror::Error)]
enum ConfigError {
    #[error(transparent)]
    Io(#[from] ::std::io::Error),
    #[error(transparent)]
    Scan(#[from] ::yaml_rust2::ScanError),
}

async fn parse_extra_config(extra_config_path: &Path) -> Result<AdditionalConfig, String> {
    ::toml::from_str::<AdditionalConfig>(
        &::smol::fs::read_to_string(&extra_config_path)
            .await
            .map_err(|err| {
                ::log::error!("could not read {extra_config_path:?}\n{err}");
                format!("could not read {extra_config_path:?}")
            })?,
    )
    .map_err(|err| {
        ::log::error!("could not parse {extra_config_path:?}\n{err}");
        format!("could not parse {extra_config_path:?}")
    })
}

impl App {
    pub fn game_as_native(
        &self,
        game_id: GameId,
    ) -> Option<impl 'static + Future<Output = Option<(NativeGameConfig, Option<DynamicImage>)>>>
    {
        let Some(game) = self.games.by_id(game_id) else {
            ::log::warn!("could not find game with id {game_id}");
            return None;
        };
        let thumb = game.thumb.clone();
        let use_wayland = self.settings.get::<UseWayland>().is_enabled();

        match &game.game {
            Game::Lutris(game) => {
                let GameId::Lutris(lutris_id) = game_id else {
                    ::log::error!(
                        "cannot convert lutris game without lutris id to native game, id: {game_id}"
                    );
                    return None;
                };
                let name = game.name.clone();
                let runner = game.runner.clone();
                let hidden = game.hidden;
                let installed_at = game.installed_at;
                let yml_dir = self.settings.get::<YmlDir>();
                let configpath = format!("{yml_dir}/{}.yml", game.configpath);
                let extra_config_path = self
                    .settings
                    .xdg()
                    .get_config_file(format!("games/{lutris_id}.toml"))
                    .tap_none(|| ::log::error!("could not get games/{lutris_id} in config dir"))?;

                Some(async move {
                    let config = ::smol::fs::read_to_string(&configpath)
                        .await
                        .map_err(|err| ::log::error!("could not read {configpath:?}\n{err}"))
                        .ok()?;
                    let config = lutris_config::Config::parse(&config)
                        .map_err(|err| ::log::error!("could not parse {configpath:?}\n{err}"))
                        .ok()?;
                    let extra_config = if extra_config_path.exists() {
                        parse_extra_config(&extra_config_path)
                            .await
                            .map_err(|err| ::log::error!("could not parse extra config\n{err}"))
                            .ok()
                    } else {
                        None
                    };

                    let mut game = LutrisCtx {
                        config: &config,
                        exe: &config.game.exe,
                        extra_config: extra_config.as_ref(),
                        name: &name,
                        runner,
                        wine_prefix: config.game.prefix.as_deref(),
                        hidden,
                        installed_at,
                        id: game_id,
                    }
                    .into_native()
                    .map_err(|err| ::log::error!("could not convert game context to native\n{err}"))
                    .ok()?;

                    if use_wayland {
                        if let Entry::Vacant(entry) = game.env.entry(String::from("DISPLAY")) {
                            entry.insert(EnvValue::Unset { unset: true });
                        }
                        if let Entry::Vacant(entry) =
                            game.env.entry(String::from("PROTON_ENABLE_WAYLAND"))
                        {
                            entry.insert(EnvValue::Value(String::from("1")));
                        }
                    }

                    let name = &game.name;
                    let thumb = thumb.as_ref().and_then(|thumb| match thumb {
                        ::iced_widget::image::Handle::Path(_, path) => ::image::open(path)
                            .map_err(|err| {
                                ::log::warn!(
                                    "failed to convert thumbnail to an image for {name:?}\n{err}"
                                )
                            })
                            .ok(),
                        ::iced_widget::image::Handle::Bytes(_, bytes) => ::image::load_from_memory(
                            bytes,
                        )
                        .map_err(|err| {
                            ::log::warn!(
                                "failed to convert thumbnail to an image for {name:?}\n{err}"
                            )
                        })
                        .ok(),
                        ::iced_widget::image::Handle::Rgba {
                            width,
                            height,
                            pixels,
                            ..
                        } => ::image::RgbaImage::from_raw(*width, *height, pixels.to_vec())
                            .tap_none(|| {
                                ::log::warn!("failed to convert thumbnail to an image for {name:?}")
                            })
                            .map(DynamicImage::from),
                    });
                    Some((game, thumb))
                })
            }
            Game::Native { .. } => None,
        }
    }

    /// Run a native game.
    pub fn run_native_game(
        &mut self,
        mut game: NativeGameConfig,
        run_mode: RunMode,
    ) -> Task<Message> {
        if game.disabled {
            ::log::warn!("not running disabled game\n{game:#?}");
            return Task::none();
        }
        let settings = self.settings.snapshot();
        let sink_builder = self.sink_builder.clone();
        if self.settings.get::<UseWayland>().is_enabled()
            && let Entry::Vacant(entry) = game.env.entry(String::from("DISPLAY"))
        {
            entry.insert(EnvValue::Unset { unset: true });
        };
        let game_native = game.clone();
        let run_game = ::smol::unblock(move || {
            ::smol::block_on(async {
                let runtime_dir = settings
                    .xdg()
                    .get_runtime_directory()
                    .map_err(|err| ::log::error!("could not get runtime directory\n{err}"))
                    .ok()?;
                let path = runtime_dir.join("spel-katalog-daemon-ipc.sock");
                ::log::info!("sending game run ipc request\n{game:#?}");
                let run_config = daemon::request::RunConfig {
                    config: game,
                    run_mode,
                    settings,
                };
                let message = ::katalog_lib::ipc::Message {
                    key: "run",
                    body: run_config,
                }
                .serialized()
                .map_err(|err| ::log::error!("could not serialize run message\n{err}"))
                .ok()?;
                ::log::info!("sending run request:\n{:#?}", message.unsealed());
                let response =
                    ::katalog_lib::ipc::exchange(&path, message, b"run.response", Some(b"run.err"))
                        .await
                        .map_err(|err| ::log::error!("run request returned an error\n{err}"))
                        .ok()?
                        .body_deserialized::<daemon::response::Run>()
                        .map_err(|err| {
                            ::log::error!("could not deserialize rresponse to run request\n{err}")
                        })
                        .ok()?;

                match response {
                    daemon::response::Run::CreatedPipe { name, path, pid } => {
                        let copy_output = async move {
                            let fifo = ::smol::fs::File::open(&path)
                                .await
                                .map_err(|err| ::log::error!("could not open game pipe\n{err}"))
                                .ok()?;
                            let [stdout, _] = sink_builder
                                .writers(|| name)
                                .map_err(|err| ::log::error!("could get sink builder\n{err}"))
                                .ok()?;
                            let writer = stdout.into_async();
                            _ = ::smol::io::copy(fifo, writer).await;
                            Some(())
                        };
                        Some(Task::batch([
                            Task::done(Message::ViewProcess { pid }),
                            Task::future(copy_output).discard(),
                        ]))
                    }
                    daemon::response::Run::CouldNotRun { name } => {
                        ::log::error!("could not run {name}");
                        None
                    }
                }
            })
        });

        let settings = self.settings.snapshot();
        let sink_builder = self.sink_builder.clone();
        let task = async move {
            if let Some(batch) = run_game.await {
                return batch;
            };

            ::log::info!("could not connect to daemon ipc socket, running game from app");

            let (tx, _) = id_channel();
            let Some(run_native) = ::spel_katalog_run::run_native_game(
                game_native,
                run_mode,
                &settings,
                sink_builder,
                tx,
            ) else {
                return Task::none();
            };

            run_native
                .await
                .map(Message::from)
                .map_or_else(Task::none, Task::done)
        };

        Task::future(task).then(::core::convert::identity)
    }

    pub fn run_game(&mut self, id: GameId, safety: Safety, no_game: bool) -> Task<Message> {
        let Some(game) = self.games.by_id(id) else {
            status!(&self.sender, "could not run game with id {id}");
            return Task::none();
        };

        let game = match &game.game {
            Game::Lutris(lutris_game) => lutris_game,
            Game::Native(native_game) => {
                let uuid = native_game.uuid;
                let games_db = self.games_db.clone();
                let run_shell = match safety {
                    Safety::None | Safety::Sandbox => false,
                    Safety::SandboxShell => true,
                };
                return Task::<Option<Message>>::future(async move {
                    let game = ::smol::unblock(move || games_db.get_game(uuid))
                        .await
                        .map_err(|err| ::log::error!("could not game with id {uuid}\n{err}"))
                        .ok()?
                        .pipe(Box::new);

                    Some(if run_shell {
                        Message::RunShellNative(game)
                    } else {
                        Message::RunGameNative(game)
                    })
                })
                .and_then(Task::done);
            }
        };

        let lutris_id = match id {
            GameId::Lutris(lutris_id) => lutris_id,
            GameId::Native(uuid) => {
                ::log::error!("lutris game somehow gotten for uuid {uuid}");
                return Task::none();
            }
        };

        let lutris = self.settings.get::<LutrisExe>().clone();
        let firejail = self.settings.get::<FirejailExe>().clone();
        let term = self.settings.get::<TermCommand>().clone();
        let bwrap = self.settings.get::<BubblewrapExe>().clone();
        let umu = self.settings.get::<UmuRunExe>().clone();
        let shell = self.settings.get::<ShellExe>().clone();
        let gamescope = self.settings.get::<GamescopeExe>().clone();
        let use_gamescope = self.settings.get::<UseGamescope>().is_yes();
        let sandbox_mode = *self.settings.get::<SandboxMode>();
        let sandbox_ro_dirs = sandbox_ro_dirs(&self.settings);
        let dll_overrides = dll_overrides(&self.settings);
        let slug = game.slug.clone();
        let name = game.name.clone();
        let runner = game.runner.clone();
        let hidden = game.hidden;
        let installed_at = game.installed_at;
        let net_disabled = self.settings.get::<Network>().is_disabled();
        let sink_builder = self.sink_builder.clone();
        let yml_dir = self.settings.get::<YmlDir>();
        let configpath = format!("{yml_dir}/{}.yml", game.configpath);
        let Some(extra_config_path) = self
            .settings
            .xdg()
            .get_config_file(format!("games/{lutris_id}.toml"))
        else {
            ::log::error!("could not get games/{lutris_id}.toml in config dir");
            return Task::none();
        };

        let (send_open, recv_open) = oneshot_broadcast();

        let cmd_task = Task::future(async move {
            let config = async {
                let config = ::smol::fs::read_to_string(&configpath).await?;
                let config = lutris_config::Config::parse(&config)?;
                Ok::<_, ConfigError>(config)
            };

            let config = match config.await {
                Ok(config) => config,
                Err(err) => {
                    ::log::error!("while loading config {configpath:?}\n{err}");
                    return "could not load config for game".to_owned().into();
                }
            };

            let extra_config = if extra_config_path.exists() {
                match parse_extra_config(&extra_config_path).await {
                    Err(err) => return err.into(),
                    Ok(additional) => Some(additional),
                }
            } else {
                None
            };

            let rungame = if no_game {
                None
            } else {
                Some(format!("lutris:rungameid/{lutris_id}"))
            };

            fn wl(p: impl AsRef<OsStr>) -> OsString {
                let mut s = OsString::new();
                s.push("--whitelist=");
                s.push(p);
                s
            }

            let (stdout, stderr) = match sink_builder.build(|| SinkIdentity::GameId(lutris_id)) {
                Ok([stdout, stderr]) => (stdout, stderr),
                Err(err) => {
                    ::log::error!("could not create process output sinks\n{err}");
                    return "could not create output sinks".to_owned().into();
                }
            };

            let cmd = match (safety, sandbox_mode) {
                (Safety::None, _) => {
                    ::log::info!("executing {lutris:?} with arguments\n{:#?}", [&rungame]);
                    ::smol::process::Command::new(lutris)
                        .args(rungame)
                        .kill_on_drop(true)
                        .stdout(stdout)
                        .stderr(stderr)
                        .status()
                }
                (Safety::Sandbox, SandboxMode::Firejail) => {
                    let mut args = Vec::new();
                    ::log::info!("parsed game config\n{config:#?}");
                    if let Some(additional) = extra_config
                        .map(|additional| additional.sandbox_root)
                        .filter(|roots| !roots.is_empty())
                    {
                        args.extend(additional.into_iter().map(wl));
                    } else {
                        args.push(wl(config
                            .game
                            .common_parent(|| ::spel_katalog_settings::HOME.as_path())));
                    }

                    if net_disabled {
                        args.push("--net=none".into());
                    }

                    args.push(lutris.as_os_str().into());

                    if let Some(rungame) = rungame {
                        args.push(rungame.into());
                    };

                    ::log::info!("executing {firejail:?} with arguments\n{args:#?}");

                    ::smol::process::Command::new(firejail)
                        .args(args)
                        .kill_on_drop(true)
                        .stdout(stdout)
                        .stderr(stderr)
                        .status()
                }

                (Safety::SandboxShell, SandboxMode::Firejail) => {
                    ::log::error!("shell requires sandbox mode of bubblewrap");
                    return "only bubblewrap supported for shell".to_owned().into();
                }
                (safety, SandboxMode::Bubblewrap) => {
                    let ctx = LutrisUmuCtx {
                        common: CommonUmuCtx {
                            bwrap: bwrap.as_path(),
                            term: &term,
                            umu: umu.as_path(),
                            net_disabled,
                            sandbox_ro_dirs,
                            callback: Callback::new(|| send_open.send(())),
                            shell: shell.as_path(),
                            dll_overrides,
                            gamescope: gamescope.as_path(),
                            use_gamescope,
                            sink_builder,
                        },
                        lutris: LutrisCtx {
                            config: &config,
                            exe: &config.game.exe,
                            extra_config: extra_config.as_ref(),
                            name: &name,
                            runner,
                            wine_prefix: config.game.prefix.as_deref(),
                            hidden,
                            installed_at,
                            id,
                        },
                    };

                    let (tx, _) = id_channel();

                    return if safety.is_sandbox_shell() {
                        ctx.run_shell(tx).await.into()
                    } else {
                        ctx.run(tx).await.into()
                    };
                }
            };

            send_open.send(());

            match cmd.await {
                Ok(status) => format!("{name} exited with {status}").into(),
                Err(err) => {
                    ::log::error!("could not run {slug}\n{err}");
                    format!("could not run {slug}").into()
                }
            }
        });

        let to_open = *self.settings.get::<OnRun>();
        let open_process_list = Task::future(async move {
            match recv_open.recv_async().await {
                Some(_) => match to_open {
                    OnRun::Process => {
                        ::log::warn!("OnRun::Process is currently not implemented");
                        None
                    }
                    OnRun::Info => Some(Message::Quick(QuickMessage::OpenGameInfo)),
                    OnRun::None => None,
                },
                None => {
                    ::log::error!("could not receive open signel through oneshot");
                    None
                }
            }
        })
        .then(|msg| msg.map_or_else(Task::none, Task::done));

        Task::batch([cmd_task, open_process_list])
    }
}
