use ::core::convert::identity;
use ::std::path::PathBuf;

use ::iced_core::{Size, window};
use ::iced_runtime::Task;
use ::image::{DynamicImage, imageops::FilterType};
use ::spel_katalog_common::{IntoOrRequest, OrRequest};
use ::spel_katalog_formats::{
    InstallerConfig, InstallerPrepareConfig, NativeGameConfig, RunMode, TagId,
};
use ::spel_katalog_games::SelDir;
use ::spel_katalog_settings::{
    FilterMode, Load, LutrisDb, Network, Settings, Show, TrustedVariants,
};
use ::tap::Pipe;
use ::uuid::Uuid;

use crate::{
    App, Message, QuickMessage, Safety,
    app::{Popup, WindowType},
    pane_view,
};

#[derive(Default)]
#[non_exhaustive]
struct WindowToggleSettings<'a> {
    keep_if_last: bool,
    window_settings: Option<&'a dyn Fn() -> window::Settings>,
}

impl App {
    fn find_windows(
        &self,
        mut condition: impl FnMut(&WindowType) -> bool,
    ) -> impl Iterator<Item = window::Id> {
        self.windows
            .iter()
            .filter_map(move |(k, v)| condition(v).then_some(*k))
    }

    fn toggle_window(
        &self,
        condition: impl FnMut(&WindowType) -> bool,
        factory: impl 'static + Send + FnMut() -> WindowType,
        settings: WindowToggleSettings,
    ) -> Task<Message> {
        let mut windows = self.find_windows(condition).peekable();
        if windows.peek().is_some() {
            if !settings.keep_if_last || self.windows.len() > 1 {
                Task::batch(
                    windows
                        .map(::iced_runtime::window::close)
                        .collect::<Box<[_]>>(),
                )
            } else {
                ::log::info!("refusing to close this window type with no other windows shown");
                Task::none()
            }
        } else {
            let (_, task) = ::iced_runtime::window::open(
                settings
                    .window_settings
                    .map_or_else(Default::default, |factory| factory()),
            );
            let mut factory = factory;
            task.map(move |id| Message::OpenWindow(id, factory()))
        }
    }

    fn convert_all(&self) -> impl 'static + Future<Output = Vec<(Uuid, NativeGameConfig)>> {
        let game_db = self.games_db.clone();
        let futures = self
            .games
            .all()
            .iter()
            .filter_map(|game| self.game_as_native(game.id()))
            .collect::<Vec<_>>();

        async move {
            let mut games = Vec::new();
            for future in futures {
                let Some((game, thumb)) = future.await else {
                    continue;
                };
                games.extend(Self::convert_game(game_db.clone(), game, thumb).await);
            }
            ::log::info!("all games converted");
            games
        }
    }

    async fn convert_game(
        game_db: ::spel_katalog_native::Pool,
        game: NativeGameConfig,
        thumb: Option<DynamicImage>,
    ) -> Option<(Uuid, NativeGameConfig)> {
        ::smol::unblock(move || {
            let name = &game.name;
            let uuid = Uuid::now_v7();
            game_db
                .insert_game(uuid)
                .maybe_thumb(thumb.as_ref())
                .insert(&game)
                .map_err(|err| ::log::error!("failed to insert {name:?} into database\n{err}"))
                .ok()?;

            Some((uuid, game))
        })
        .await
    }

    async fn prefill_installer(
        settings: Settings,
        installer_config: InstallerConfig,
    ) -> Option<Task<Message>> {
        let (installer, installer_task) = ::spel_katalog_installer::Installer::new(
            &settings,
            installer_config
                .into_prepare_config(|game_dir| {
                    ::spel_katalog_installer::Installer::open_path(game_dir)
                })
                .await?,
        );

        let (id, open_task) = ::iced_runtime::window::open(Default::default());

        let add_task = Task::done(Message::OpenWindow(
            id,
            WindowType::Installer(Box::new(installer)),
        ));

        Some(open_task.discard().chain(add_task.chain(
            installer_task.map(move |message| Message::Installer(id, OrRequest::Message(message))),
        )))
    }

    fn open_installer(&mut self, hidden: Option<bool>) -> Task<Message> {
        let settings = self.settings.clone();
        Task::<Option<_>>::future(async move {
            let source = settings
                .get::<::spel_katalog_settings::InstallSource>()
                .to_path_buf();

            let (parent, choice) = ::spel_katalog_installer::Installer::open(source).await?;
            let (installer, installer_task) = ::spel_katalog_installer::Installer::new(
                &settings,
                InstallerPrepareConfig {
                    parent,
                    choice,
                    hidden,
                    thumbnail: None,
                    move_game: None,
                    drives: Default::default(),
                    bind: Default::default(),
                    ro_bind: Default::default(),
                    env: Default::default(),
                },
            );

            let (id, open_task) = ::iced_runtime::window::open(Default::default());

            let add_task = Task::done(Message::OpenWindow(
                id,
                WindowType::Installer(Box::new(installer)),
            ));

            Some(
                open_task.discard().chain(
                    add_task.chain(
                        installer_task.map(move |message| {
                            Message::Installer(id, OrRequest::Message(message))
                        }),
                    ),
                ),
            )
        })
        .and_then(identity)
    }

    fn quick_update(&mut self, msg: QuickMessage) -> Task<Message> {
        match msg {
            QuickMessage::Debug => {
                ::log::info!("debug action activated");
                ::log::info!("tags: {:#?}", self.tags);
                ::log::info!("tag filter: {:#?}", self.games.current_tag_filter());
                ::log::info!(
                    "additional viewed processes: {:#?}",
                    self.process_view.additional()
                );
                let (id, task) = ::iced_runtime::window::open(Default::default());

                self.open_window(
                    id,
                    WindowType::PaneView(
                        pane_view::State::builder(pane_view::PaneKind::Log.into())
                            .horizontal(pane_view::PaneKind::Terminal.into())
                            .build(),
                    ),
                );

                return task.discard();
            }
            QuickMessage::OpenInstaller => {
                return self.open_installer(None);
            }
            QuickMessage::CopyFilter => {
                return ::iced_runtime::clipboard::write(self.filter.clone());
            }
            QuickMessage::PasteFilter => {
                return ::iced_runtime::clipboard::read()
                    .and_then(|filter| Task::done(Message::Filter(filter)));
            }
            QuickMessage::OpenDatabase => {
                let Some(path) = self.settings.xdg().get_config_file("games.db") else {
                    ::log::error!("could not get config file path for \"games.db\"");
                    return Task::none();
                };
                return Task::<Option<_>>::future(::smol::unblock(move || {
                    if let Err(err) = ::open::that_detached(&path) {
                        ::log::error!("failed to open {path:?}\n{err}");
                    }
                    None
                }))
                .and_then(Task::done);
            }
            QuickMessage::ReloadGames => {
                ::log::info!("reloading games");
                self.games.clear();
                let load_lutris = || {
                    self.settings
                        .get::<LutrisDb>()
                        .to_path_buf()
                        .pipe(move |db_path| spel_katalog_games::Message::LoadDb { db_path })
                        .pipe(OrRequest::Message)
                        .pipe(Message::Games)
                        .pipe(Task::done)
                };

                let load_native = || {
                    let games_db = self.games_db.clone();
                    Task::future(::smol::unblock(move || {
                        let mut games = Vec::new();
                        games_db.gather(&mut |uuid, game| {
                            games.push((uuid, game));
                        });
                        Message::Games(OrRequest::Message(
                            ::spel_katalog_games::Message::AddNativeGames { games },
                        ))
                    }))
                };

                let load_db = match self.settings.get::<Load>() {
                    Load::Lutris => load_lutris(),
                    Load::Native => load_native(),
                    Load::Both => load_native().chain(load_lutris()),
                    Load::None => Task::none(),
                };

                return load_db;
            }
            QuickMessage::ConvertAll => {
                let future = self.convert_all();
                return Task::future(async move {
                    ::spel_katalog_games::Message::AddNativeGames {
                        games: future.await,
                    }
                    .into_message()
                    .pipe(Message::Games)
                });
            }
            QuickMessage::CloseAll => {
                self.view.hide_info();
                self.games.select(SelDir::None);
                self.filter = String::new();
                self.sort_games();
            }
            QuickMessage::ClosePane => {
                if self.view.info_shown() {
                    self.view.hide_info();
                    self.set_status("closed info pane");
                } else if self.games.selected().is_some() {
                    self.games.select(SelDir::None);
                } else if !self.filter.is_empty() {
                    self.filter = String::new();
                    self.sort_games();
                }
            }
            QuickMessage::OpenGameInfo => {
                self.view.show_info();
            }
            QuickMessage::CycleHidden => {
                let next = self.settings.get::<Show>().cycle();
                self.settings.apply_from(next);
                self.set_status(format!("cycled hidden to {next}"));
                self.sort_games();
            }
            QuickMessage::CycleFilter => {
                let next = self.settings.get::<FilterMode>().cycle();
                self.settings.apply_from(next);
                self.set_status(format!("cycled filter mode to {next}"));
                self.sort_games();
            }
            QuickMessage::ToggleNetwork => {
                let next = self.settings.get::<Network>().cycle();
                self.settings.apply_from(next);
                self.set_status(format!("toggled network to {next}"));
                self.sort_games();
            }
            QuickMessage::Next => return ::iced_runtime::widget::operation::focus_next(),
            QuickMessage::Prev => return ::iced_runtime::widget::operation::focus_previous(),
            QuickMessage::RunSelected => {
                if let Some(id) = self.games.selected() {
                    return self.run_game(id, Safety::Sandbox, false);
                }
            }
            QuickMessage::ToggleSettings => {
                return self.toggle_window(
                    |t| t.is_settings(),
                    || WindowType::Settings,
                    WindowToggleSettings {
                        window_settings: Some(&|| window::Settings {
                            size: Size {
                                width: 350.0,
                                height: 700.0,
                            },
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                );
            }
            QuickMessage::ToggleMain => {
                return self.toggle_window(
                    |t| t.is_main(),
                    || WindowType::Main,
                    WindowToggleSettings {
                        keep_if_last: true,
                        ..Default::default()
                    },
                );
            }
            QuickMessage::ShowWelcome => {
                self.popup = Some(Popup::Welcome);
            }
            QuickMessage::ShowTagFilter => {
                self.popup = Some(Popup::TagFilter);
            }
            QuickMessage::EscapeOne => {
                if self.popup.is_some() {
                    self.popup = None;
                } else if self.view.info_shown() {
                    self.view.hide_info();
                } else if self.games.selected().is_some() {
                    self.games.select(SelDir::None);
                }
            }
            QuickMessage::ShowInfo => {
                self.view.show_info();
            }
        }
        Task::none()
    }

    fn games_request(&mut self, request: ::spel_katalog_games::Request) -> Task<Message> {
        match request {
            ::spel_katalog_games::Request::ShowGame { id } => {
                let Self {
                    info,
                    games,
                    sender,
                    settings,
                    view,
                    ..
                } = self;
                if view.info_shown() && info.id() == Some(id) {
                    view.hide_info();
                } else if let Some(game) = games.by_id(id) {
                    ::log::info!("showing info for {id}");
                    return info
                        .set_game(sender, settings, game, &self.games_db)
                        .map(OrRequest::Message)
                        .map(Message::Info)
                        .then(|message| {
                            Task::done(message)
                                .chain(Task::done(Message::Quick(QuickMessage::ShowInfo)))
                        });
                } else {
                    info.clear();
                }
            }
            ::spel_katalog_games::Request::Run { id, sandbox } => {
                return self.run_game(
                    id,
                    if sandbox {
                        Safety::Sandbox
                    } else {
                        Safety::None
                    },
                    false,
                );
            }
            ::spel_katalog_games::Request::CloseInfo => {
                self.view.hide_info();
                self.games.select(SelDir::None);
            }
            ::spel_katalog_games::Request::Convert(game_id) => {
                if let Some(future) = self.game_as_native(game_id) {
                    let game_db = self.games_db.clone();
                    return Task::<Option<_>>::future(async move {
                        let (game, thumb) = future.await?;
                        let (uuid, config) = Self::convert_game(game_db, game, thumb).await?;

                        ::spel_katalog_games::Message::AddNativeGame {
                            uuid,
                            config: Box::new(config),
                        }
                        .into_message()
                        .pipe(Message::Games)
                        .pipe(Some)
                    })
                    .and_then(Task::done);
                }
            }
            ::spel_katalog_games::Request::InstallGame => {
                return self.open_installer(None);
            }
            ::spel_katalog_games::Request::AddTag(game_id, name) => {
                let game_db = self.games_db.clone();
                let game_id = match game_id {
                    ::spel_katalog_formats::GameId::Lutris(id) => {
                        ::log::warn!("application will not add tags to lutris game ({id})");
                        return Task::none();
                    }
                    ::spel_katalog_formats::GameId::Native(uuid) => uuid,
                };
                let tag = ::spel_katalog_formats::Tag { name };
                let tag_id = self.tags.entry(tag.clone()).or_insert_with(TagId::new);
                if let Some(game) = self.games.by_uuid_mut(game_id) {
                    game.tags.insert(*tag_id);
                }
                let update_info = if let ::spel_katalog_info::State::Native { state } =
                    &mut self.info
                    && state.uuid == game_id
                {
                    let tag = tag.clone();
                    state
                        .update_content(|game| {
                            game.tags.insert(tag);
                        })
                        .map(|message| {
                            message
                                .map_request(::spel_katalog_info::Request::NativeInfo)
                                .map_message(::spel_katalog_info::Message::NativeInfo)
                                .pipe(Message::Info)
                        })
                } else {
                    Task::none()
                };
                return Task::future(::smol::unblock(move || {
                    let result = game_db.update_game(game_id, &|game_config| {
                        game_config.tags.insert(tag.clone());
                    });
                    if let Err(err) = result {
                        ::log::error!(
                            "could not add tag {tag:?} to game with uuid {game_id}\n{err}"
                        );
                    }
                }))
                .discard()
                .chain(update_info);
            }
        }
        Task::none()
    }

    fn info_request(&mut self, request: ::spel_katalog_info::Request) -> Task<Message> {
        match request {
            ::spel_katalog_info::Request::NativeInfo(request) => match request {
                ::spel_katalog_info::NativeRequest::UndisplayThumbnail { id } => {
                    if let Some(game) = self.games.by_id_mut(id) {
                        game.thumb = None;
                    }
                    Task::none()
                }
                ::spel_katalog_info::NativeRequest::DisplayThumbnail { id, img } => {
                    if let Some(game) = self.games.by_id_mut(id) {
                        let ::spel_katalog_formats::Image {
                            width,
                            height,
                            bytes,
                        } = img;
                        let img = ::iced_core::image::Handle::from_rgba(width, height, bytes);
                        game.thumb = Some(img);
                    }
                    Task::none()
                }
                ::spel_katalog_info::NativeRequest::RunGame(game) => {
                    self.run_native_game(*game, RunMode::Exe)
                }
                ::spel_katalog_info::NativeRequest::RunShell(game) => {
                    self.run_native_game(*game, RunMode::Shell)
                }
                ::spel_katalog_info::NativeRequest::RunInit(game) => {
                    self.run_native_game(*game, RunMode::Init)
                }
                ::spel_katalog_info::NativeRequest::UpdateGame {
                    uuid,
                    tags,
                    disabled,
                    hidden,
                } => {
                    if let Some(game) = self.games.by_uuid_mut(uuid) {
                        game.tags = tags
                            .into_iter()
                            .map(|tag| *self.tags.entry(tag).or_insert_with(TagId::new))
                            .collect();
                        game.hidden = hidden;
                        if let ::spel_katalog_formats::Game::Native(game) = &mut **game {
                            game.disabled = disabled;
                        }
                    }
                    self.games.sort(&self.settings, &self.filter);
                    Task::none()
                }
            },
            ::spel_katalog_info::Request::RemoveImage { slug } => self
                .games
                .update(
                    ::spel_katalog_games::Message::RemoveImage { slug },
                    &self.sender,
                    &self.settings,
                    &self.filter,
                    &self.games_db,
                    &self.tags,
                )
                .map(Message::Games),
            ::spel_katalog_info::Request::SetImage { slug, image } => self
                .games
                .update(
                    ::spel_katalog_games::Message::SetImage {
                        slug,
                        image,
                        add_to_cache: true,
                    },
                    &self.sender,
                    &self.settings,
                    &self.filter,
                    &self.games_db,
                    &self.tags,
                )
                .map(Message::Games),
            ::spel_katalog_info::Request::RunGame { id, sandbox } => {
                self.run_game(id, Safety::from(sandbox), false)
            }
            ::spel_katalog_info::Request::OpenShell { id } => {
                self.run_game(id, Safety::SandboxShell, false)
            }
            ::spel_katalog_info::Request::RunLutrisInSandbox { id } => {
                self.run_game(id, Safety::Sandbox, true)
            }
        }
    }

    const fn should_re_sort(msg: &::spel_katalog_settings_view::Message) -> bool {
        use ::spel_katalog_settings::Delta;
        let ::spel_katalog_settings_view::Message::Delta(delta) = msg else {
            return false;
        };
        matches!(
            &delta,
            Delta::FilterMode(..) | Delta::Show(..) | Delta::SortBy(..) | Delta::SortDir(..)
        )
    }

    async fn install_game_(
        game_db: ::spel_katalog_native::Pool,
        config: Box<NativeGameConfig>,
        thumbnail: Option<::spel_katalog_formats::Image>,
        move_dir: Option<(PathBuf, PathBuf)>,
    ) -> Option<(Uuid, Box<NativeGameConfig>)> {
        let uuid = Uuid::now_v7();
        game_db
            .insert_game(uuid)
            .insert(&config)
            .map_err(|err| {
                ::log::error!(
                    "could not insert game {:?} into database\n{err}",
                    config.name
                )
            })
            .ok()?;

        let thumbnail = thumbnail.and_then(::spel_katalog_formats::Image::into_image);
        if let Some(thumbnail) = &thumbnail {
            let thumb;
            let thumbnail = if u32::max(thumbnail.width(), thumbnail.height()) < 230 {
                thumbnail
            } else {
                thumb = thumbnail.resize(200, 200, FilterType::Lanczos3);
                &thumb
            };
            if let Err(err) = game_db.insert_thumb(uuid).insert(thumbnail) {
                ::log::warn!("could not insert thumbnail for {uuid}\n{err}");
            }
        }

        if let Some((src, dest)) = move_dir
            && let Err(err) = ::smol::fs::rename(&src, &dest).await
        {
            ::log::error!("could not rename {src:?} to {dest:?}\n{err}");
            if let Err(err) = game_db.remove_game(uuid) {
                ::log::error!(
                    "cleanup of inserted game failed, database might still contain config\n{err}"
                );
            }
            return None;
        }

        Some((uuid, config))
    }

    /// Open a window with the given id.
    pub fn open_window(&mut self, id: ::iced_core::window::Id, window_type: WindowType) {
        self.windows.insert(id, window_type);
    }

    pub fn install_game(
        &mut self,
        id: window::Id,
        config: Box<NativeGameConfig>,
        thumbnail: Option<::spel_katalog_formats::Image>,
        move_dir: Option<(PathBuf, PathBuf)>,
    ) -> Task<Message> {
        let game_db = self.games_db.clone();
        Self::install_game_(game_db, config, thumbnail, move_dir)
            .pipe(Task::future)
            .and_then(move |(uuid, config)| {
                ::spel_katalog_games::Message::AddNativeGame { uuid, config }
                    .into_message()
                    .pipe(Message::Games)
                    .pipe(Task::done)
                    .chain(::iced_runtime::window::close(id))
            })
    }

    pub fn update(&mut self, msg: Message) -> Task<Message> {
        match msg {
            Message::Quick(quick) => return self.quick_update(quick),
            Message::Status(status) => {
                self.set_status(status);
                return Task::none();
            }
            Message::Filter(filter) => {
                self.filter = filter;
                self.games.sort(&self.settings, &self.filter);
            }
            Message::Settings(message) => {
                let should_re_sort = Self::should_re_sort(&message);
                let task = self
                    .settings
                    .update(message, &self.sender)
                    .map(Message::Settings);

                if should_re_sort {
                    self.sort_games();
                }

                return task;
            }
            Message::View(message) => return self.view.update(message),
            Message::Terminal(message) => return self.terminal.update(message).map(From::from),
            Message::Games(message) => match message {
                OrRequest::Message(message) => {
                    return self
                        .games
                        .update(
                            message,
                            &self.sender,
                            &self.settings,
                            &self.filter,
                            &self.games_db,
                            &self.tags,
                        )
                        .map(Message::Games);
                }
                OrRequest::Request(request) => return self.games_request(request),
            },

            Message::Info(message) => match message {
                OrRequest::Message(message) => {
                    return self
                        .info
                        .update(
                            message,
                            &self.sender,
                            &self.settings,
                            &|id| self.games.by_id(id).map(|g| &g.game),
                            &self.games_db,
                        )
                        .map(Message::Info);
                }
                OrRequest::Request(request) => return self.info_request(request),
            },

            Message::ViewProcess { pid } => {
                ::log::info!("viewing process: {pid}");
                self.process_view.add_pid(pid);
            }
            Message::OpenWindow(id, window_type) => {
                self.open_window(id, window_type);
            }
            Message::CloseWindow(id) => {
                self.windows.remove(&id);
                if self.windows.is_empty() {
                    self.sink_builder = ::spel_katalog_sink::SinkBuilder::Inherit;
                    return ::iced_runtime::exit();
                }
            }
            Message::PaneView(id, msg) => {
                if let Some(WindowType::PaneView(view)) = self.windows.get_mut(&id) {
                    return view.update(msg);
                }
            }
            Message::LogView(message) => {
                return self.log_view.update(message).map(Message::LogView);
            }
            Message::Installer(id, msg) => {
                if let Some(WindowType::Installer(installer)) = self.windows.get_mut(&id) {
                    return match msg {
                        OrRequest::Message(msg) => installer
                            .update(msg, &self.settings)
                            .map(move |msg| Message::Installer(id, msg)),
                        OrRequest::Request(req) => match req {
                            ::spel_katalog_installer::Request::Close => {
                                ::iced_runtime::window::close(id)
                            }
                            ::spel_katalog_installer::Request::InstallGame {
                                config,
                                thumbnail,
                                move_dir,
                            } => self.install_game(id, config, thumbnail, move_dir),
                        },
                    };
                }
            }
            Message::Ipc(config) => {
                return Task::future(Self::prefill_installer(self.settings.snapshot(), config))
                    .and_then(identity);
            }
            Message::RunGameNative(game) => {
                return self.run_native_game(*game, RunMode::Exe);
            }
            Message::RunShellNative(game) => {
                return self.run_native_game(*game, RunMode::Shell);
            }
            Message::TagFilter(or_request) => match or_request {
                OrRequest::Message(message) => {
                    let Self {
                        tag_filter, tags, ..
                    } = self;
                    return tag_filter.update(message, tags).map(Message::TagFilter);
                }
                OrRequest::Request(req) => match req {
                    ::spel_katalog_tag_filter::Request::SetFilter(tag_filters) => {
                        self.games.set_tag_filter(tag_filters);
                        self.games.sort(&self.settings, &self.filter);
                    }
                },
            },
            Message::ProcessView(message) => {
                return self.process_view.update(message).map(Message::ProcessView);
            }
        }
        Task::none()
    }
}
