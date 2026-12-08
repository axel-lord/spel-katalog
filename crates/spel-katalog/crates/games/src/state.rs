//! [State], [Message] and [Request] impls.

use ::core::{cell::Cell, convert::identity, iter, mem, ops::ControlFlow, time::Duration};
use ::std::{
    io::Cursor,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
};

use ::derive_more::{Deref, DerefMut, IsVariant};
use ::iced_aw::ContextMenu;
use ::iced_core::{Color, Length::Fill, Shadow, Vector, text::Wrapping};
use ::iced_futures::Subscription;
use ::iced_runtime::Task;
use ::iced_widget::{self as widget, Sensor, container, stack};
use ::image::{ImageFormat, RgbaImage};
use ::itertools::Itertools;
use ::palette::Mix;
use ::parking_lot::Mutex;
use ::rayon::iter::{IndexedParallelIterator, IntoParallelIterator, ParallelIterator};
use ::rusqlite::{Connection, Statement, named_params};
use ::rustc_hash::FxHashSet;
use ::spel_katalog_color::HsluvaConv;
use ::spel_katalog_common::{IntoOrRequest, OrRequest, StatusSender, async_status, status};
use ::spel_katalog_formats::{Game, GameId, NativeGameConfig, TagStorage};
use ::spel_katalog_gather::{
    CoverGatherer, CoverGathererOptions, LoadDbError, load_games_from_database,
    load_thumbnail_database,
};
use ::spel_katalog_list_menu::ListMenu;
use ::spel_katalog_profiler as timing;
use ::spel_katalog_settings::{CoverartDir, Settings, UnloadThumbnails};
use ::tap::{Conv, Pipe};
use ::uuid::Uuid;

use crate::{Element, Games, games::WithThumb};

/// Filename of thumbnails cache database.
const THUMBNAILS_FILENAME: &str = "thumbnails.db";

/// State of games element.
#[derive(Debug, Default, Deref, DerefMut)]
pub struct State {
    #[deref]
    #[deref_mut]
    /// Game collection.
    games: Games,
    /// Queue used for batching caching of thumbnails.
    cache_queue: (Vec<String>, Vec<::spel_katalog_formats::Image>),
    /// Indices of currently selected games.
    selected: Option<GameId>,
    /// How many columns to display.
    columns: Cell<usize>,
}

/// What direction to select element in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, IsVariant)]
pub enum SelDir {
    /// Select element above current.
    Up,
    /// Select element bellow current.
    Down,
    /// Select element to the left of current.
    Left,
    /// Select element to the right of current.
    Right,
    /// Deselect element.
    None,
}

/// Internal message used for games element.
#[derive(Debug, IsVariant, Clone)]
pub enum Message {
    /// Load games from local lutris database.
    LoadDb {
        /// Path to database to load.
        db_path: PathBuf,
    },
    /// Add games.
    AddGames {
        /// Games to add.
        games: Vec<Game>,
    },
    /// Add a single game.
    AddNativeGames {
        /// Games to add.
        games: Vec<(Uuid, NativeGameConfig)>,
    },
    /// Add a single game.
    AddNativeGame {
        /// Uuid of game to add.
        uuid: Uuid,
        /// Config of game.
        config: Box<NativeGameConfig>,
    },
    /// Set thumbnails.
    SetImages {
        /// Slugs for games to set thumbnails for.
        slugs: Vec<String>,
        /// Thumbnails to set.
        images: Vec<::spel_katalog_formats::Image>,
        /// True if images should be added to cache.
        add_to_cache: bool,
    },
    /// Set a single thumbnail.
    SetImage {
        /// Slug.
        slug: String,
        /// Image.
        image: ::spel_katalog_formats::Image,
        /// If true image should be added to cache.
        add_to_cache: bool,
    },
    /// Remove a thumbnail from game and cache.
    RemoveImage {
        /// Game slug.
        slug: String,
    },
    /// Update used thumbnail for native game.
    UpdateThumbnail {
        /// Uuid of game to update thumbnail for.
        uuid: Uuid,
        /// Thumbnail to use.
        thumbnail: Option<::spel_katalog_formats::Image>,
        /// Instant thumbnail was requested.
        instant: timing::Instant,
    },
    /// Update multiple thumbnails.
    UpdateThumbnails(Arc<[(Uuid, Option<::spel_katalog_formats::Image>)]>),
    /// Update thumbnail used for thumbnail.
    UpdateThumbThumb {
        /// Uuid of game to update thumb thumb for.
        uuid: Uuid,
        /// Thumbnail thumbnail to use.
        thumb_thumb: Option<::spel_katalog_formats::Image>,
    },
    /// Update multiple thumb thumbs.
    UpdateThumbThumbs(Arc<[(Uuid, Option<::spel_katalog_formats::Image>)]>),
    /// Load thumbnail from database.
    LoadThumbnail(Uuid, timing::Instant),
    /// Load multiple thumbnails.
    LoadThumbnails(Arc<[Uuid]>),
    /// Move selection.
    Select(SelDir),
    /// Select an id.
    SelectId(GameId),
    /// Batch select game.
    BatchSelect(GameId),
    /// FLush thumbnail cache to database.
    FlushCache,
    /// Force re-sort of games.
    Sort,
}

/// Requests for other widgets.
#[derive(Debug, IsVariant, Clone)]
pub enum Request {
    /// Set currently chosen game.
    ShowGame {
        /// Id of game
        id: GameId,
    },
    /// Run a game.
    Run {
        /// Id of game.
        id: GameId,
        /// Should the game be sandboxed.
        sandbox: bool,
    },
    /// Close game info
    CloseInfo,
    /// Convert game to native.
    Convert(GameId),
    /// Open game install view.
    InstallGame,
    /// Add a tag to a game.
    AddTag(GameId, String),
}

/// Messages produced by game areas.
#[derive(Debug, Clone, Copy)]
pub enum AreaMessage {
    /// Select a game.
    Select {
        /// Numeric id of game.
        id: GameId,
    },
    /// Given id was batch selected.
    BatchSelect {
        /// Numeric id game.
        id: GameId,
    },
    /// Run game.
    Run {
        /// Numeric id of game.
        id: GameId,
        /// Should the game be sandboxed.
        sandbox: bool,
    },
}

impl From<AreaMessage> for OrRequest<Message, Request> {
    fn from(value: AreaMessage) -> Self {
        match value {
            AreaMessage::Select { id } => OrRequest::Message(Message::SelectId(id)),
            AreaMessage::BatchSelect { id } => OrRequest::Message(Message::BatchSelect(id)),
            AreaMessage::Run { id, sandbox } => OrRequest::Request(Request::Run { id, sandbox }),
        }
    }
}

/// Generate smaller thumbnail for thumbnail.
fn generate_thumb_thumb(
    thumbnail: ::spel_katalog_formats::Image,
) -> Option<::spel_katalog_formats::Image> {
    let ::spel_katalog_formats::Image {
        width,
        height,
        bytes,
    } = thumbnail;

    let dim = width.min(height).min(20);
    let thumbnail = RgbaImage::from_raw(width, height, bytes.into())?
        .pipe(::image::DynamicImage::from)
        .resize(dim, dim, ::image::imageops::FilterType::Lanczos3)
        .conv::<::spel_katalog_formats::Image>();

    Some(thumbnail)
}

/// Load thumbnail for uuid.
fn load_thumb(
    games_db: ::spel_katalog_native::Pool,
    uuid: Uuid,
    instant: timing::Instant,
) -> Option<[Task<Message>; 2]> {
    let thumbnail = games_db.get_thumb(uuid).ok()?;
    let thumbnail = ::spel_katalog_native::thumbnail(thumbnail);

    Some([
        Message::UpdateThumbnail {
            uuid,
            thumbnail: Some(thumbnail.clone()),
            instant,
        }
        .pipe(Task::done),
        Task::future(::smol::unblock(move || generate_thumb_thumb(thumbnail))).and_then(
            move |thumb_thumb| {
                Message::UpdateThumbThumb {
                    uuid,
                    thumb_thumb: Some(thumb_thumb),
                }
                .pipe(Task::done)
            },
        ),
    ])
}

/// Load multiple thumbnails.
fn load_thumbs(
    games_db: ::spel_katalog_native::Pool,
    uuids: Arc<[Uuid]>,
) -> Option<[Task<Message>; 2]> {
    let thumbnails = games_db
        .get_thumbs(&mut uuids.iter().copied())
        .map_err(|err| ::log::error!("could not load thumbnails\n{err}"))
        .ok()?;

    let thumbnails = thumbnails
        .into_iter()
        .map(|(uuid, thumbnail)| (uuid, ::spel_katalog_native::thumbnail(thumbnail)))
        .collect::<Vec<_>>();

    let update_task = thumbnails
        .iter()
        .map(|(uuid, thumb)| (*uuid, Some(thumb.clone())))
        .collect::<Arc<_>>()
        .pipe(Message::UpdateThumbnails)
        .pipe(Task::done);

    let thumb_thumb_task = ::smol::unblock(move || {
        thumbnails
            .into_iter()
            .map(|(uuid, thumb)| (uuid, generate_thumb_thumb(thumb)))
            .collect::<Arc<_>>()
    })
    .pipe(Task::future)
    .map(Message::UpdateThumbThumbs);

    Some([update_task, thumb_thumb_task])
}

impl State {
    /// Get current amount of columns.
    pub const fn columns(&self) -> usize {
        self.columns.get()
    }

    /// Get id of currently selected game, if any.
    pub const fn selected(&self) -> Option<GameId> {
        self.selected
    }

    /// Deselect game.
    pub const fn deselect(&mut self) {
        self.selected = None;
    }

    /// Subscription used by games state.
    pub fn subscription(&self) -> Subscription<Message> {
        if !self.cache_queue.0.is_empty() {
            ::iced_futures::backend::default::time::every(Duration::from_secs_f64(0.1))
                .map(|_| Message::FlushCache)
        } else {
            Subscription::none()
        }
    }

    /// Update internal state and send messages.
    pub fn update(
        &mut self,
        msg: Message,
        tx: &StatusSender,
        settings: &Settings,
        filter: &str,
        game_db: &::spel_katalog_native::Pool,
        tags: &TagStorage,
    ) -> Task<OrRequest<Message, Request>> {
        match msg {
            Message::Sort => {
                self.sort(settings, filter);
                Task::none()
            }
            Message::LoadDb { db_path } => {
                let tx = tx.clone();
                let tags = TagStorage::clone(tags);
                Task::future(async move {
                    match ::smol::unblock(move || load_games_from_database(&db_path, &tags)).await {
                        Ok(games) => games
                            .pipe(|games| Message::AddGames { games })
                            .pipe(OrRequest::Message)
                            .pipe(Task::done),
                        Err(err) => match err {
                            LoadDbError::Sqlite(error) => {
                                ::log::error!("an sqlite error occurred\n{error}");
                                async_status!(tx, "an sqlite error occurred").await;
                                Task::none()
                            }
                        },
                    }
                })
                .then(identity)
            }
            Message::AddGames { games } => {
                self.add_games(
                    games.into_iter().map(|game| WithThumb {
                        game,
                        thumb: None,
                        thumb_thumb: None,
                        batch_selected: false,
                        shadows: None,
                        ghost: false,
                    }),
                    settings,
                    filter,
                );

                status!(tx, "read games from database");

                self.find_cached(settings)
            }
            Message::AddNativeGames { games } => {
                self.add_games(
                    games
                        .into_iter()
                        .map(|(uuid, game)| WithThumb::from_native(uuid, game, tags)),
                    settings,
                    filter,
                );
                Task::none()
            }
            Message::AddNativeGame { uuid, config } => {
                self.add_games(
                    iter::once(WithThumb::from_native(uuid, *config, tags)),
                    settings,
                    filter,
                );
                Task::none()
            }
            Message::SetImages {
                slugs,
                images,
                add_to_cache,
            } => {
                for (slug, image) in slugs.iter().zip(&images) {
                    self.set_image(slug, image.clone());
                }

                if add_to_cache {
                    let (slug_queue, image_queue) = &mut self.cache_queue;
                    slug_queue.extend(slugs);
                    image_queue.extend(images);
                }

                Task::none()
            }
            Message::SetImage {
                slug,
                image,
                add_to_cache,
            } => {
                self.set_image(&slug, image.clone());

                if add_to_cache {
                    let (slugs, images) = &mut self.cache_queue;
                    slugs.push(slug);
                    images.push(image);
                }

                Task::none()
            }
            Message::UpdateThumbnail {
                uuid,
                thumbnail,
                instant: _,
            } => {
                if let Some(game) = self.by_uuid_mut(uuid) {
                    game.thumb = thumbnail.map(|t| t.map(::iced_core::image::Handle::from_rgba));
                }
                Task::none()
            }
            Message::UpdateThumbnails(thumbs) => {
                for (uuid, thumbnail) in thumbs.iter().cloned() {
                    if let Some(game) = self.by_uuid_mut(uuid) {
                        game.thumb =
                            thumbnail.map(|t| t.map(::iced_core::image::Handle::from_rgba));
                    }
                }
                Task::none()
            }
            Message::FlushCache => {
                let (slugs, images) = mem::take(&mut self.cache_queue);
                if let Some(cache_path) = settings.xdg().get_cache_home() {
                    Task::future(cache_images(slugs, images, cache_path, tx.clone()))
                        .then(|_| Task::none())
                } else {
                    ::log::error!("could not get cache dir for application");
                    Task::none()
                }
            }
            Message::RemoveImage { slug } => {
                self.remove_image(&slug);
                if let Some(cache_path) = settings.xdg().get_cache_home() {
                    Task::future(uncache_image(slug, cache_path)).then(|_| Task::none())
                } else {
                    ::log::error!("could not get cache dir for application");
                    Task::none()
                }
            }
            Message::Select(sel_dir) => {
                self.select(sel_dir);
                Task::none()
            }
            Message::SelectId(id) => {
                self.selected = Some(id);
                Task::done(OrRequest::Request(Request::ShowGame { id }))
            }
            Message::BatchSelect(id) => {
                if let Some(game) = self.games.by_id_mut(id) {
                    game.batch_selected = !game.batch_selected;
                }
                Task::none()
            }
            Message::LoadThumbnail(uuid, instant) => {
                let games_db = game_db.clone();
                ::smol::unblock(move || load_thumb(games_db, uuid, instant))
                    .pipe(Task::future)
                    .and_then(Task::batch)
                    .map(OrRequest::Message)
            }
            Message::LoadThumbnails(uuids) => {
                let games_db = game_db.clone();
                ::smol::unblock(move || load_thumbs(games_db, uuids))
                    .pipe(Task::future)
                    .and_then(Task::batch)
                    .map(OrRequest::Message)
            }
            Message::UpdateThumbThumb { uuid, thumb_thumb } => {
                if let Some(game) = self.by_uuid_mut(uuid) {
                    game.thumb_thumb =
                        thumb_thumb.map(|t| t.map(::iced_core::image::Handle::from_rgba));
                }
                Task::none()
            }
            Message::UpdateThumbThumbs(thumb_thumbs) => {
                for (uuid, thumb_thumb) in thumb_thumbs.iter().cloned() {
                    if let Some(game) = self.by_uuid_mut(uuid) {
                        game.thumb_thumb =
                            thumb_thumb.map(|t| t.map(::iced_core::image::Handle::from_rgba));
                    }
                }
                Task::none()
            }
        }
    }

    /// Find cached images.
    pub fn find_cached(&mut self, settings: &Settings) -> Task<OrRequest<Message, Request>> {
        let Some(cache_dir) = settings.xdg().get_cache_home() else {
            ::log::error!("could not get cache dir");
            return Task::none();
        };
        let cover_dir = settings.get::<CoverartDir>().to_path_buf();

        let game_slugs = self
            .all()
            .iter()
            .filter_map(|game| game.slug().map(ToOwned::to_owned))
            .collect::<Vec<_>>();

        let find_cached = ::smol::unblock(move || {
            let db_path = cache_dir.join(THUMBNAILS_FILENAME);
            let (slugs, images) = load_thumbnail_database(&db_path)
                .map_err(|err| ::log::warn!("could not load thumbnail cache at {db_path:?}\n{err}"))
                .unwrap_or_default()
                .into_iter()
                .unzip();
            let mut game_slugs = FxHashSet::from_iter(game_slugs);

            for slug in &slugs {
                game_slugs.remove(slug);
            }

            let game_slugs = Vec::from_iter(game_slugs);

            (game_slugs, slugs, images)
        });

        Task::future(find_cached).then(move |(game_slugs, slugs, images)| {
            let set_images = Message::SetImages {
                slugs,
                images,
                add_to_cache: false,
            }
            .pipe(OrRequest::Message)
            .pipe(Task::done);

            let load_covers = if !game_slugs.is_empty() {
                ::log::info!(
                    "looking for {} thumbnails in {cover_dir:?}",
                    game_slugs.len()
                );
                CoverGatherer::with_options(
                    &cover_dir,
                    CoverGathererOptions {
                        slugs: Some(game_slugs),
                        ..Default::default()
                    },
                )
                .map_err(|err| ::log::warn!("could not read cover dir {cover_dir:?}\n{err}"))
                .map(|cover_gatherer| cover_gatherer.into_stream().pipe(Task::stream))
                .ok()
                .unwrap_or_else(Task::none)
                .map(|(slug, image)| Message::SetImage {
                    slug,
                    image,
                    add_to_cache: true,
                })
                .map(OrRequest::Message)
            } else {
                ::log::info!("no need to load covers from {cover_dir:?}");
                Task::none()
            };

            Task::batch([set_images, load_covers])
        })
    }

    /// Deselect all batch selected games.
    pub fn deselect_batch(&mut self) {
        for game in self.all_mut() {
            if game.batch_selected {
                game.batch_selected = false;
            }
        }
    }

    /// Select a game in a direction.
    pub fn select(&mut self, sel_dir: SelDir) {
        use SelDir::{Down, Left, Right, Up};
        let Some(selected) = self.selected else {
            self.selected = match sel_dir {
                Up | Left => self.displayed().next_back(),
                Down | Right => self.displayed().next(),
                SelDir::None => Option::None,
            }
            .map(|game| game.id());
            return;
        };

        let m = |game: &WithThumb| game.id() == selected;

        let idx = match sel_dir {
            Up | Left => self.displayed().rev().position(m),
            Down | Right => self.displayed().position(m),
            SelDir::None => Option::None,
        };

        let Some(idx) = idx else {
            self.selected = None;
            self.select(sel_dir);
            return;
        };

        self.selected = match sel_dir {
            Up => self.displayed().rev().cycle().nth(idx + self.columns()),
            Down => self.displayed().cycle().nth(idx + self.columns()),
            Left => self.displayed().rev().cycle().nth(idx + 1),
            Right => self.displayed().cycle().nth(idx + 1),
            SelDir::None => Option::None,
        }
        .map(|game| game.id());
    }

    /// Get a card to display a game thumbnail.
    fn card<'a>(
        &self,
        game: &'a WithThumb,
        settings: &'a Settings,
    ) -> Element<'a, OrRequest<Message, Request>> {
        let id = game.id();
        let handle = game.thumb.as_ref().or(game.thumb_thumb.as_ref());
        let selected = self.selected;
        let name = game.name.as_str();

        fn base(theme: &::iced_core::Theme) -> container::Style {
            let style = container::bordered_box(theme);
            style
                .border(style.border.rounded(2).width(0))
                .shadow(Shadow {
                    color: Color::BLACK,
                    offset: Vector::ZERO,
                    blur_radius: 3.0,
                })
        }

        fn batch_and_select(theme: &::iced_core::Theme) -> container::Style {
            base(theme).background(::iced_core::Color::from_hsluva(
                theme
                    .palette()
                    .primary
                    .into_hsluva()
                    .mix(theme.palette().danger.into_hsluva(), 0.3),
            ))
        }

        fn select(theme: &::iced_core::Theme) -> container::Style {
            base(theme).background(theme.palette().primary.scale_alpha(0.9))
        }

        fn batch(theme: &::iced_core::Theme) -> container::Style {
            base(theme).background(theme.palette().danger.scale_alpha(0.9))
        }

        fn not_selected(theme: &::iced_core::Theme) -> container::Style {
            base(theme).background(theme.palette().background.scale_alpha(0.95))
        }

        let style: fn(&::iced_core::Theme) -> container::Style =
            match (selected, game.batch_selected) {
                (Some(id), false) if game.id() == id => select,
                (Some(id), true) if game.id() == id => batch_and_select,
                (_, true) => batch,
                (_, false) => not_selected,
            };

        let text = widget::text(name)
            .wrapping(Wrapping::WordOrGlyph)
            .size(14)
            .pipe(container)
            .padding(3)
            .style(style)
            .pipe(widget::bottom_center)
            .padding(3);

        let element = match handle {
            Some(handle) => {
                let image = widget::image(handle)
                    .width(Fill)
                    .content_fit(::iced_core::ContentFit::Contain);
                widget::mouse_area(stack([image.into(), text.into()]))
            }
            None => widget::mouse_area(text),
        }
        .interaction(::iced_core::mouse::Interaction::Pointer)
        .on_release(AreaMessage::Select { id })
        .on_middle_release(AreaMessage::Run { id, sandbox: true })
        .pipe(Element::from)
        .map(OrRequest::<Message, Request>::from);

        let element = ContextMenu::new(element, move || {
            let menu = ListMenu::new()
                .label("Spel Katalog")
                .separator()
                .button("Install Game", || Request::InstallGame.into_request())
                .separator()
                .label("Game")
                .separator()
                .button("Run", move || {
                    Request::Run { id, sandbox: true }.into_request()
                })
                .button("Batch", move || Message::BatchSelect(id).into_message())
                .button("Info", move || Message::SelectId(id).into_message())
                .separator()
                .button("Convert", move || Request::Convert(id).into_request());

            let quick_tags = settings.get::<::spel_katalog_settings::QuickTags>().trim();
            if !quick_tags.is_empty()
                && let Ok(quick_tags) = ::shell_words::split(quick_tags)
            {
                quick_tags
                    .into_iter()
                    .fold(
                        menu.separator().label("Add Tag").separator(),
                        |menu, tag| {
                            menu.button(tag.clone(), move || {
                                Request::AddTag(id, tag.clone()).into_request()
                            })
                        },
                    )
                    .into()
            } else {
                menu.into()
            }
        })
        .into();

        // with_sensor(element)
        element
    }

    /// Render elements.
    pub fn view<'a>(&'a self, settings: &'a Settings) -> Element<'a, OrRequest<Message, Request>> {
        let should_unload_thumbnails = settings.get::<UnloadThumbnails>().is_yes();
        widget::responsive(move |size| {
            let columns = ((size.width / 150.0) as usize).clamp(1, 24);
            self.columns.set(columns);

            spel_katalog_widget::scrollable(widget::Column::new().width(Fill).spacing(4).extend(
                self.displayed().chunks(columns).into_iter().map(|chunk| {
                    let mut grid = widget::Grid::new().columns(columns).spacing(4);
                    let mut watched = Vec::new();

                    for game in chunk {
                        grid = grid.push(self.card(game, settings));
                        if let GameId::Native(uuid) = game.id() {
                            watched.push(uuid);
                        }
                    }

                    let watched = Arc::<[_]>::from(watched);

                    if watched.is_empty() {
                        grid.into()
                    } else {
                        let sensor = Sensor::new(grid)
                            .key((watched.first().copied(), watched.last().copied()));

                        if should_unload_thumbnails {
                            let watched = watched.clone();
                            sensor.on_hide(
                                Message::UpdateThumbnails(
                                    watched.iter().cloned().map(|uuid| (uuid, None)).collect(),
                                )
                                .into_message(),
                            )
                        } else {
                            sensor
                        }
                        .on_show(move |_| Message::LoadThumbnails(watched.clone()).into_message())
                        .anticipate(200)
                        .into()
                    }
                }),
            ))
            .id(widget::Id::new("games-view"))
            .into()
        })
        .pipe(Element::from)
    }
}

/// Create cache directory.
async fn create_cache_dir(cache_path: &Path, tx: StatusSender) -> ControlFlow<()> {
    if let Err(err) = ::smol::fs::create_dir_all(&cache_path).await {
        ::log::error!("could not create cache directory {cache_path:?}\n{err}");
        status!(tx, "could not create {cache_path:?}");
        ControlFlow::Break(())
    } else {
        ControlFlow::Continue(())
    }
}

/// Remove an image from cache.
async fn uncache_image(slug: String, cache_path: PathBuf) {
    let result = ::smol::unblock(move || uncache_image_blocking(slug, cache_path)).await;
    match result {
        Ok(_) => {}
        Err(err) => ::log::error!("could not uncache thumbnails\n{err}"),
    }
}

/// Add an image to cache.
async fn cache_images(
    slugs: Vec<String>,
    images: Vec<::spel_katalog_formats::Image>,
    cache_path: PathBuf,
    tx: StatusSender,
) {
    if create_cache_dir(&cache_path, tx).await.is_break() {
        return;
    }

    let result = ::smol::unblock(move || cache_images_blocking(slugs, images, cache_path)).await;
    match result {
        Ok(_) => {}
        Err(err) => ::log::error!("could not cache thumbnails\n{err}"),
    }
}

/// SQL to create image table.
const CREATE_IMAGE_TABLE: &str = r#"
CREATE TABLE IF NOT EXISTS images(
    slug TEXT NOT NULL UNIQUE ON CONFLICT REPLACE,
    image BLOB NOT NULL
)
"#;

/// SQL to insert image into table.
const INSERT_IMAGE: &str = r#"
INSERT INTO images (slug, image) VALUES (:slug, :image)   
"#;

/// SQL to remove image from table.
const REMOVE_IMAGE: &str = r#"
DELETE FROM images WHERE slug = :slug
"#;

/// Convert image to png.
fn convert_slug_image(
    slug: String,
    image: ::spel_katalog_formats::Image,
) -> Option<(String, Vec<u8>)> {
    let ::spel_katalog_formats::Image {
        width,
        height,
        bytes,
    } = image;
    let image = RgbaImage::from_raw(width, height, bytes.into())?;
    let mut buf = Vec::<u8>::new();

    if let Err(err) = image.write_to(&mut Cursor::new(&mut buf), ImageFormat::Png) {
        ::log::error!("failed to convert thumbnail for {slug} to png\n{err}");
        return None;
    };

    Some((slug, buf))
}

/// Insert image into database.
fn insert_image(stmt: &mut Statement<'_>, slug: String, image: Vec<u8>) {
    if let Err(err) = stmt.execute(named_params! {":slug": slug, ":image": image}) {
        ::log::error!("failed to save thumbnail for {slug} to cache\n{err}");
    }
}

/// Remove image from database.
fn remove_image(stmt: &mut Statement<'_>, slug: String) {
    if let Err(err) = stmt.execute(named_params! {":slug": slug}) {
        ::log::error!("failed to remove thumbnail for {slug} from cache\n{err}");
    }
}

/// Blocking portion of image uncaching.
fn uncache_image_blocking(slug: String, cache_path: PathBuf) -> Result<(), ::rusqlite::Error> {
    let cache_path = cache_path.join(THUMBNAILS_FILENAME);
    let db = Connection::open(&cache_path)?;

    let mut stmt = db.prepare_cached(CREATE_IMAGE_TABLE)?;
    stmt.execute([])?;

    let mut stmt = db.prepare_cached(REMOVE_IMAGE)?;
    remove_image(&mut stmt, slug);
    Ok(())
}

/// Blocking portion of image caching.
fn cache_images_blocking(
    slugs: Vec<String>,
    images: Vec<::spel_katalog_formats::Image>,
    cache_path: PathBuf,
) -> Result<(), ::rusqlite::Error> {
    static LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));
    let lock = &*LOCK;
    let lock = lock.lock();

    let cache_path = cache_path.join(THUMBNAILS_FILENAME);
    let db = Connection::open(&cache_path)?;

    let mut stmt = db.prepare_cached(CREATE_IMAGE_TABLE)?;
    stmt.execute([])?;

    let mut stmt = db.prepare_cached(INSERT_IMAGE)?;

    let mut slugs_images = Vec::new();
    slugs
        .into_iter()
        .zip(images)
        .collect::<Vec<_>>()
        .into_par_iter()
        .map(|(slug, image)| convert_slug_image(slug, image))
        .collect_into_vec(&mut slugs_images);

    for (slug, image) in slugs_images.into_iter().flatten() {
        insert_image(&mut stmt, slug, image);
    }

    drop(lock);
    Ok(())
}
