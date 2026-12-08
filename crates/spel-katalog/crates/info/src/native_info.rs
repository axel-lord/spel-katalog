//! Info view for native game.

use ::core::ops::Not;
use ::std::{borrow::Cow, io::Cursor, sync::Arc};

use ::derive_more::From;
use ::iced_aw::ContextMenu;
use ::iced_core::{
    Alignment::{self, Center},
    Font,
    Length::{self, Fill},
    keyboard::{Key, Modifiers, key},
};
use ::iced_runtime::Task;
use ::iced_widget::{
    self as widget,
    text_editor::{self, Action, Binding, Content, Edit},
};
use ::image::ImageFormat;
use ::rfd::AsyncFileDialog;
use ::smol::unblock;
use ::spel_katalog_assets as assets;
use ::spel_katalog_common::{IntoOrRequest, OrRequest, in_place::PushMaybe as _, w};
use ::spel_katalog_formats::{GameId, NativeGameConfig, Tag};
use ::spel_katalog_list_menu::ListMenu;
use ::spel_katalog_native::Pool;
use ::spel_katalog_settings::Settings;
use ::spel_katalog_settings::{CompToolsDir, ThmubnailSource};
use ::spel_katalog_widget::{WidgetExt as _, icon, monospace};
use ::tap::{Pipe, TapOptional};
use ::uuid::Uuid;

use crate::{Element, native_table::InfoTable};

/// Short message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum QuickMessage {
    /// Indent current line.
    Indent,
    /// Unindent current line.
    Unindent,
    /// Remove thumbnail of game.
    RemoveThumb,
    /// Add thumbnail to game.
    AddThumb,
    /// Save thumbnail of game.
    SaveThumb,
    /// Run game.
    Run,
    /// Run shell for game.
    Shell,
    /// Initialize prefix.
    Init,
    /// Open game directory.
    Open,
    /// Discard changes.
    Discard,
    /// Save changes.
    Save,
    /// Copy selected text.
    Copy,
    /// Paste clipboard into text editor.
    Paste,
    /// Undo last edit action.
    Undo,
    /// Redo last edit action.
    Redo,
    /// Add a bind to game config.
    AddBind,
    /// Add a specific compatability tool.
    AddCompTool,
    /// Add a blank tag.
    AddTag,
    /// Set use_gamescope to true.
    UseGamescope,
    /// Open dialog to select exe.
    OpenExeDialog,
    /// Disable game.
    AddDisabled,
}

/// Message in use by native info view.
#[derive(Debug, Clone, From)]
pub enum Message {
    /// Update conf_view.
    ConfAction(widget::text_editor::Action),
    /// Set content of text editor.
    SetConfig(Box<NativeGameConfig>),
    /// Update content of text editor.
    UpdateConfig(Box<NativeGameConfig>),
    /// Quick message.
    #[from]
    Quick(QuickMessage),
    /// Set displayed thumbnail.
    UpdateThumb(Option<::spel_katalog_formats::Image>),
}

/// Request in use by native info view.
#[derive(Debug, Clone)]
pub enum Request {
    /// Remove thumbnail from games view.
    UndisplayThumbnail {
        /// Id of game to undisplay thumbnail for.
        id: GameId,
    },
    /// Add thumbnail to games view.
    DisplayThumbnail {
        /// Id of game to display thumbnail for.
        id: GameId,
        /// Thumbnail image.
        img: ::spel_katalog_formats::Image,
    },
    /// Update game data.
    UpdateGame {
        /// Uuid of game.
        uuid: Uuid,
        /// Tags to use.
        tags: Vec<Tag>,
        /// Is the game disabled/enabled.
        disabled: bool,
        /// Is the game hidden/shown.
        hidden: bool,
    },
    /// Run a game.
    RunGame(Box<NativeGameConfig>),
    /// Run shell for a game.
    RunShell(Box<NativeGameConfig>),
    /// Init prefix for a game.
    RunInit(Box<NativeGameConfig>),
}

/// State of native game display.
#[derive(Debug)]
pub struct State {
    /// Game uuid.
    pub uuid: Uuid,
    /// Config view.
    conf_view: Content,
    /// Old config versions.
    history: Vec<String>,
    /// Future config versions.
    future: Vec<String>,
    /// Game thumbnail.
    thumb: Option<::iced_core::image::Handle>,
}

impl State {
    /// Construct new state.
    pub fn new(uuid: Uuid, game: NativeGameConfig, game_db: &Pool) -> (Self, Task<Message>) {
        let mut state = Self {
            uuid,
            conf_view: Content::new(),
            history: Vec::new(),
            future: Vec::new(),
            thumb: None,
        };

        if let Ok(content) = ::toml::to_string_pretty(&game) {
            state.set_content(content);
        };

        let game_db = game_db.clone();
        (
            state,
            Task::<Option<_>>::future(::smol::unblock(move || {
                let thumbnail = game_db.get_thumb(uuid).ok()?;
                let thumbnail = ::spel_katalog_native::thumbnail(thumbnail);
                Some(Message::UpdateThumb(Some(thumbnail)))
            }))
            .and_then(Task::done),
        )
    }

    /// Set game config in use.
    pub fn set_config(&mut self, config: NativeGameConfig, flush_history: bool) {
        match ::toml::to_string_pretty(&config) {
            Ok(text) => {
                self.future.clear();
                if !flush_history {
                    self.history.push(self.conf_view.text());
                }

                self.set_content(text);

                if flush_history {
                    self.history.clear();
                }
            }
            Err(err) => ::log::warn!(
                "could not serialize game config for {uuid}\n{err}",
                uuid = self.uuid
            ),
        }
    }

    /// Set text content of config editor.
    pub fn set_content(&mut self, content: String) {
        w::set_text_editor_content(&mut self.conf_view, content);
    }

    /// Create a function that is ran with the parsed
    /// content of text editot if valid.
    pub fn with_content<T: 'static + Send>(
        &self,
        with: impl 'static + Send + FnOnce(NativeGameConfig) -> Option<T>,
    ) -> Task<T> {
        let content = self.conf_view.text();
        Task::<Option<_>>::future(::smol::unblock(move || {
            let game = ::toml::from_str::<NativeGameConfig>(&content)
                .map_err(|err| ::log::error!("content is not formatted correctly\n{err}"))
                .ok()?;
            with(game)
        }))
        .and_then(Task::done)
    }

    /// I content can be parsed create create a task with it.
    pub fn get_content(&self) -> Task<NativeGameConfig> {
        self.with_content(Some)
    }

    /// Update displayed content.
    pub fn update_content(
        &self,
        update: impl 'static + Send + FnOnce(&mut NativeGameConfig),
    ) -> Task<OrRequest<Message, Request>> {
        self.with_content(move |mut game| {
            update(&mut game);
            Box::new(game)
                .pipe(Message::UpdateConfig)
                .into_message()
                .pipe(Some)
        })
    }

    /// Update state using message.
    pub fn update(
        &mut self,
        message: Message,
        game_db: &Pool,
        settings: &Settings,
    ) -> Task<OrRequest<Message, Request>> {
        match message {
            Message::SetConfig(config) => {
                self.set_config(*config, true);
                Task::none()
            }
            Message::UpdateConfig(config) => {
                self.set_config(*config, false);
                Task::none()
            }
            Message::ConfAction(action) => {
                if action.is_edit() {
                    self.history.push(self.conf_view.text());
                    self.future.clear();
                }
                self.conf_view.perform(action);
                Task::none()
            }
            Message::UpdateThumb(thumb) => {
                self.thumb = thumb.map(
                    |::spel_katalog_formats::Image {
                         width,
                         height,
                         bytes,
                     }| {
                        ::iced_core::image::Handle::from_rgba(width, height, bytes)
                    },
                );
                Task::none()
            }
            Message::Quick(message) => match message {
                QuickMessage::AddDisabled => self.get_content().then(|mut game| {
                    game.disabled = true;
                    Box::new(game)
                        .pipe(Message::UpdateConfig)
                        .into_message()
                        .pipe(Task::done)
                }),
                QuickMessage::AddCompTool => {
                    let comp_tool_dir = settings.get::<CompToolsDir>().to_path_buf();
                    self.get_content()
                        .then(move |mut game| {
                            let comp_tool_dir = comp_tool_dir.clone();
                            Task::<Option<_>>::future(async move {
                                let dialog = AsyncFileDialog::new()
                                    .set_directory(&comp_tool_dir)
                                    .pick_folder()
                                    .await
                                    .tap_none(|| ::log::info!("no comp tool chosen"))?;

                                game.env.insert(
                                    "PROTONPATH".to_owned(),
                                    dialog.path().as_os_str().to_string_lossy().into(),
                                );

                                Box::new(game)
                                    .pipe(Message::UpdateConfig)
                                    .into_message()
                                    .pipe(Some)
                            })
                        })
                        .and_then(Task::done)
                }
                QuickMessage::AddTag => self.get_content().then(|mut game| {
                    game.tags.insert(Tag::default());
                    Box::new(game)
                        .pipe(Message::UpdateConfig)
                        .into_message()
                        .pipe(Task::done)
                }),
                QuickMessage::AddBind => self
                    .get_content()
                    .then(|mut game| {
                        Task::<Option<_>>::future(async move {
                            game.bind.push(
                                game.exe
                                    .parent()
                                    .map_or_else(AsyncFileDialog::new, |parent| {
                                        AsyncFileDialog::new().set_directory(parent)
                                    })
                                    .pick_folder()
                                    .await
                                    .tap_none(|| ::log::warn!("no folder chosen"))?
                                    .path()
                                    .to_path_buf()
                                    .pipe(::spel_katalog_formats::Bind::mirrored),
                            );

                            Box::new(game)
                                .pipe(Message::UpdateConfig)
                                .pipe(OrRequest::Message)
                                .pipe(Some)
                        })
                    })
                    .and_then(Task::done),
                QuickMessage::UseGamescope => self.get_content().then(|mut game| {
                    game.use_gamescope = Some(true);
                    if game.gamescope_args.is_empty() {
                        game.gamescope_args.push(String::from("--scaler=integer"));
                    }

                    Box::new(game)
                        .pipe(Message::UpdateConfig)
                        .into_message()
                        .pipe(Task::done)
                }),
                QuickMessage::Run => self.with_content(|game| {
                    if !game.disabled {
                        Box::new(game)
                            .pipe(Request::RunGame)
                            .pipe(OrRequest::Request)
                            .pipe(Some)
                    } else {
                        ::log::warn!("run not available for disabled games");
                        None
                    }
                }),
                QuickMessage::Shell => self.with_content(|game| {
                    if !game.disabled {
                        Box::new(game)
                            .pipe(Request::RunShell)
                            .pipe(OrRequest::Request)
                            .pipe(Some)
                    } else {
                        ::log::warn!("shell not available for disabled games");
                        None
                    }
                }),
                QuickMessage::Init => self.with_content(|game| {
                    if !game.disabled {
                        Box::new(game)
                            .pipe(Request::RunInit)
                            .pipe(OrRequest::Request)
                            .pipe(Some)
                    } else {
                        ::log::warn!("init not available for disabled games");
                        None
                    }
                }),
                QuickMessage::Open => self.with_content(|game| {
                    let parent = game.exe.parent().tap_none(|| {
                        ::log::error!("game executable {exe:?} has not parent", exe = game.exe)
                    })?;

                    if let Err(err) = ::open::that_detached(parent) {
                        ::log::error!("failed to open {parent:?}\n{err}");
                    }

                    None
                }),
                QuickMessage::Save => {
                    let game_db = game_db.clone();
                    let uuid = self.uuid;
                    self.with_content(move |game| {
                        game_db
                            .insert_game(uuid)
                            .insert(&game)
                            .map_err(|err| {
                                ::log::error!("could not insert game {uuid} into database\n{err}")
                            })
                            .ok()?;

                        let update_tags = Request::UpdateGame {
                            uuid,
                            tags: game.tags.iter().cloned().collect(),
                            hidden: game.hidden,
                            disabled: game.disabled,
                        }
                        .pipe(OrRequest::Request);
                        let set_config = Box::new(game)
                            .pipe(Message::SetConfig)
                            .pipe(OrRequest::Message);

                        Some([set_config, update_tags])
                    })
                    .then(|messages| Task::batch(messages.map(Task::done)))
                }
                QuickMessage::Discard => {
                    let game_db = game_db.clone();
                    let uuid = self.uuid;
                    Task::<Option<Message>>::future(::smol::unblock(move || {
                        game_db
                            .get_game(uuid)
                            .map_err(|err| {
                                ::log::error!("could not get game with uuid {uuid}\n{err}")
                            })
                            .ok()
                            .map(Box::new)
                            .map(Message::SetConfig)
                    }))
                    .and_then(Task::done)
                    .map(OrRequest::Message)
                }
                QuickMessage::Indent => {
                    self.conf_view.perform(Action::Edit(Edit::Indent));
                    Task::none()
                }
                QuickMessage::Unindent => {
                    self.conf_view.perform(Action::Edit(Edit::Unindent));
                    Task::none()
                }
                QuickMessage::RemoveThumb => {
                    let uuid = self.uuid;
                    let game_db = game_db.clone();
                    self.thumb = None;
                    Task::future(async move {
                        if let Err(err) = unblock(move || game_db.remove_thumb(uuid)).await {
                            ::log::warn!(
                                "failed to remove thumbnail for {uuid} in database\n{err}"
                            );
                        }
                        GameId::Native(uuid)
                            .pipe(|id| Request::UndisplayThumbnail { id })
                            .pipe(OrRequest::Request)
                    })
                }
                QuickMessage::SaveThumb => {
                    let uuid = self.uuid;
                    let game_db = game_db.clone();

                    Task::future(async move {
                        let mut buf = Vec::<u8>::new();
                        game_db
                            .get_thumb(uuid)
                            .map_err(|err| {
                                ::log::error!("could not get thumbnail for {uuid}\n{err}")
                            })
                            .ok()?
                            .write_to(Cursor::new(&mut buf), ImageFormat::Png)
                            .map_err(|err| {
                                ::log::error!("failed to encode thumbnail for {uuid}\n{err}")
                            })
                            .ok()?;

                        let file = AsyncFileDialog::new()
                            .add_filter("png", &["png"])
                            .save_file()
                            .await
                            .tap_none(|| {
                                ::log::warn!("no path chosen to save thumbnail of {uuid} to")
                            })?;

                        ::smol::fs::write(file.path(), &buf)
                            .await
                            .map_err(|err| {
                                ::log::error!(
                                    "failed to write thumbnail of {uuid} to {path:?}\n{err}",
                                    path = file.path()
                                )
                            })
                            .ok()?;

                        Some(())
                    })
                    .and_then(|_| Task::none())
                }
                QuickMessage::AddThumb => {
                    let uuid = self.uuid;
                    let game_db = game_db.clone();
                    let location = settings.get::<ThmubnailSource>().to_path_buf();

                    Task::future(async move {
                        let file = AsyncFileDialog::new()
                            .set_title("Set Thumbnail")
                            .set_directory(location)
                            .add_filter(
                                "image",
                                &[
                                    "png", "jpg", "jpeg", "avif", "webp", "bmp", "tga", "tiff",
                                    "gif", "ico", "pnm", "ff", "exr",
                                ],
                            )
                            .pick_file()
                            .await
                            .tap_none(|| ::log::info!("no thumbnail chosen for {uuid}"))?;

                        let content = ::smol::fs::read(file.path())
                            .await
                            .map_err(|err| {
                                ::log::error!("could not read {path:?}\n{err}", path = file.path())
                            })
                            .ok()?;

                        let image = ::image::load_from_memory(&content)
                            .map_err(|err| {
                                ::log::error!("could not load {path:?}\n{err}", path = file.path())
                            })
                            .ok()?;

                        let thumb = ::spel_katalog_native::make_square_thumbnail(Cow::Owned(image))
                            .tap_none(|| ::log::warn!("could not make thubmnail square"))?;

                        game_db
                            .insert_thumb(uuid)
                            .insert(&thumb)
                            .map_err(|err| {
                                ::log::error!(
                                    "could not insert thumbnail {path:?} into database\n{err}",
                                    path = file.path()
                                )
                            })
                            .ok()?;

                        let thumbnail = ::spel_katalog_native::thumbnail(thumb.into_owned());

                        [
                            Request::DisplayThumbnail {
                                id: GameId::Native(uuid),
                                img: thumbnail.clone(),
                            }
                            .into_request()
                            .pipe(Task::done),
                            thumbnail
                                .pipe(Some)
                                .pipe(Message::UpdateThumb)
                                .into_message()
                                .pipe(Task::done),
                        ]
                        .pipe(Some)
                    })
                    .and_then(Task::batch)
                }
                QuickMessage::OpenExeDialog => self
                    .get_content()
                    .then(|mut config| {
                        Task::<Option<_>>::future(async move {
                            let mut file = AsyncFileDialog::new().set_title("Select Executable");

                            if let Some(location) = config.exe.parent() {
                                file = file.set_directory(location);
                            }

                            let file = file
                                .pick_file()
                                .await
                                .tap_none(|| ::log::info!("no exe chosen for {:?}", config.name))?;

                            config.exe = file.path().to_path_buf();

                            Box::new(config)
                                .pipe(Message::UpdateConfig)
                                .into_message()
                                .pipe(Some)
                        })
                    })
                    .and_then(Task::done),
                QuickMessage::Paste => ::iced_runtime::clipboard::read().and_then(|content| {
                    content
                        .pipe(Arc::new)
                        .pipe(Edit::Paste)
                        .pipe(Action::Edit)
                        .pipe(Message::ConfAction)
                        .pipe(OrRequest::Message)
                        .pipe(Task::done)
                }),
                QuickMessage::Copy => self
                    .conf_view
                    .selection()
                    .map(::iced_runtime::clipboard::write)
                    .unwrap_or_else(Task::none),
                QuickMessage::Undo => {
                    if let Some(content) = self.history.pop() {
                        self.future.push(self.conf_view.text());
                        self.set_content(content);
                    }
                    Task::none()
                }
                QuickMessage::Redo => {
                    if let Some(content) = self.future.pop() {
                        self.history.push(self.conf_view.text());
                        self.set_content(content);
                    }
                    Task::none()
                }
            },
        }
    }

    /// Draw game titlebar.
    pub fn titlebar<'a, M: 'a + From<crate::Message> + Clone>(
        &'a self,
        game: &'a ::spel_katalog_formats::Game,
        thumb: Option<&'a widget::image::Handle>,
        id: GameId,
        shadows: Option<GameId>,
        buttons: Element<'a, M>,
    ) -> Element<'a, M> {
        const DIM: u32 = 200;
        let name = game.name.as_str();
        let thumb = self.thumb.as_ref().or(thumb);
        w::col()
            .push(
                w::row()
                    .push(
                        widget::text(name)
                            .wrapping(widget::text::Wrapping::WordOrGlyph)
                            .width(Fill)
                            .align_x(Center),
                    )
                    .push(buttons)
                    .align_y(Alignment::Start),
            )
            .push(spel_katalog_widget::rule::horizontal())
            .push(
                w::row()
                    .align_y(Alignment::Start)
                    .height(DIM)
                    .push(
                        thumb
                            .map_or_else(
                                || {
                                    widget::button("Add Thumbnail")
                                        .on_press_with(|| QuickMessage::AddThumb)
                                        .style(widget::button::success)
                                        .padding(3)
                                        .pipe(widget::container)
                                        .center_x(DIM)
                                        .center_y(DIM)
                                        .style(widget::container::dark)
                                        .pipe(Element::from)
                                },
                                |thumb| {
                                    ::iced_aw::widget::ContextMenu::new(
                                        widget::image(thumb).width(DIM).height(DIM),
                                        || {
                                            ListMenu::new()
                                                .label("Thumbnail")
                                                .separator()
                                                .button("Replace", || QuickMessage::AddThumb)
                                                .button("Remove", || QuickMessage::RemoveThumb)
                                                .button("Save As", || QuickMessage::SaveThumb)
                                                .into()
                                        },
                                    )
                                    .pipe(Element::from)
                                },
                            )
                            .map(|message| {
                                crate::Message::NativeInfo(Message::Quick(message)).into()
                            }),
                    )
                    .push_maybe(thumb.is_some().then(spel_katalog_widget::rule::vertical))
                    .push(
                        monospace(InfoTable { id, shadows }.get_table().to_string())
                            .wrapping(::iced_core::text::Wrapping::Glyph),
                    ),
            )
            .into()
    }

    /// Create context menu widget for editor.
    fn context_menu(&self) -> Element<'_, OrRequest<Message, crate::Request>> {
        ListMenu::new()
            .label("Config")
            .separator()
            .button_if(self.conf_view.selection().is_some(), "Copy", || {
                QuickMessage::Copy
            })
            .button("Paste", || QuickMessage::Paste)
            .separator()
            .button_if(!self.history.is_empty(), "Undo", || QuickMessage::Undo)
            .button_if(!self.future.is_empty(), "Redo", || QuickMessage::Redo)
            .separator()
            .button("Add Bind", || QuickMessage::AddBind)
            .button("Comp Tool", || QuickMessage::AddCompTool)
            .button("Gamescope", || QuickMessage::UseGamescope)
            .button("Set Exe", || QuickMessage::OpenExeDialog)
            .button("Add Tag", || QuickMessage::AddTag)
            .button("Disable", || QuickMessage::AddDisabled)
            .pipe(Element::from)
            .map(Message::Quick)
            .map(OrRequest::Message)
    }

    /// View native info.
    pub fn view(&self, settings: &Settings) -> Element<'_, OrRequest<Message, crate::Request>> {
        widget::Column::new()
            .spacing(3)
            .height(Fill)
            .width(Fill)
            .push(
                widget::Row::new()
                    .spacing(3)
                    .push(
                        icon::Icon::new(assets::run())
                            .into_outline_button(icon::outline::success)
                            .on_press(QuickMessage::Run)
                            .with_text_tooltip("Run Game"),
                    )
                    .push(
                        icon::Icon::new(assets::term())
                            .into_outline_button(icon::outline::primary)
                            .on_press(QuickMessage::Shell)
                            .with_text_tooltip("Launch a shell in game environment"),
                    )
                    .push(
                        icon::Icon::new(assets::spanner())
                            .into_outline_button(icon::outline::primary)
                            .on_press(QuickMessage::Init)
                            .with_text_tooltip("Initialize game prefix"),
                    )
                    .push(widget::space().width(Length::Fill))
                    .push(
                        icon::Icon::new(assets::folder())
                            .into_outline_button(icon::outline::primary)
                            .on_press(QuickMessage::Open)
                            .with_text_tooltip("Open game root directory"),
                    )
                    .push(
                        icon::Icon::new(assets::restore())
                            .enabled(!self.history.is_empty())
                            .into_outline_button(icon::outline::danger)
                            .on_press_maybe(
                                self.history
                                    .is_empty()
                                    .not()
                                    .then_some(QuickMessage::Discard),
                            )
                            .with_text_tooltip("Discard unsaved edits"),
                    )
                    .push(
                        icon::Icon::new(assets::save())
                            .enabled(!self.history.is_empty())
                            .into_outline_button(icon::outline::success)
                            .on_press_maybe(
                                self.history.is_empty().not().then_some(QuickMessage::Save),
                            )
                            .with_text_tooltip("Save config to database"),
                    )
                    .pipe(Element::from)
                    .map(Message::Quick)
                    .map(OrRequest::Message),
            )
            .push(ContextMenu::new(
                ::spel_katalog_widget::y_scrollable(
                    text_editor::TextEditor::new(&self.conf_view)
                        .font(Font::MONOSPACE)
                        .wrapping(::iced_core::text::Wrapping::Glyph)
                        .key_binding(|event| {
                            if let Key::Named(named) = event.modified_key {
                                match named {
                                    key::Named::Tab if event.modifiers == Modifiers::empty() => {
                                        QuickMessage::Indent
                                            .pipe(Message::Quick)
                                            .pipe(OrRequest::Message)
                                            .pipe(Binding::Custom)
                                            .pipe(Some)
                                    }

                                    key::Named::Tab if event.modifiers == Modifiers::SHIFT => {
                                        QuickMessage::Unindent
                                            .pipe(Message::Quick)
                                            .pipe(OrRequest::Message)
                                            .pipe(Binding::Custom)
                                            .pipe(Some)
                                    }
                                    _ => Binding::from_key_press(event),
                                }
                            } else if let Key::Character(chr) = event.modified_key.as_ref() {
                                match chr {
                                    "z" if event.modifiers == Modifiers::CTRL => QuickMessage::Undo
                                        .pipe(Message::Quick)
                                        .pipe(OrRequest::Message)
                                        .pipe(Binding::Custom)
                                        .pipe(Some),
                                    "y" if event.modifiers == Modifiers::CTRL => QuickMessage::Redo
                                        .pipe(Message::Quick)
                                        .pipe(OrRequest::Message)
                                        .pipe(Binding::Custom)
                                        .pipe(Some),
                                    _ => Binding::from_key_press(event),
                                }
                            } else {
                                Binding::from_key_press(event)
                            }
                        })
                        .highlight_with::<::iced_highlighter::Highlighter>(
                            ::iced_highlighter::Settings {
                                theme: match settings.get::<::spel_katalog_settings::Theme>() {
                                    ::spel_katalog_settings::Theme::SolarizedDark => {
                                        ::iced_highlighter::Theme::SolarizedDark
                                    }
                                    theme
                                        if ::spel_katalog_settings_view::conv_theme(*theme)
                                            .extended_palette()
                                            .is_dark =>
                                    {
                                        ::iced_highlighter::Theme::Base16Mocha
                                    }
                                    _ => ::iced_highlighter::Theme::InspiredGitHub,
                                },
                                token: "toml".to_owned(),
                            },
                            |h, _| h.to_format(),
                        )
                        .on_action(|action| {
                            action.pipe(Message::ConfAction).pipe(OrRequest::Message)
                        })
                        .min_height(200)
                        .padding(6),
                ),
                || self.context_menu(),
            ))
            .into()
    }
}
