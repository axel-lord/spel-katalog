//! Api to interact with daemon.

use ::core::fmt::Debug;

use ::katalog_lib::ipc::Message;
use ::spel_katalog_formats::{InstallerConfig, daemon::response::Children};
use ::xdg::BaseDirectories;

/// Name of the ipc channel for the application.
const APP_SOCKET: &str = "spel-katalog-ipc.sock";

/// Name of the ipc channel for the daemon.
const DAEMON_SOCKET: &str = "spel-katalog-daemon-ipc.sock";

/// Installation request failed.
#[derive(Debug, ::thiserror::Error)]
pub enum InstallError {
    /// Exchange with ipc daemon failed.
    #[error(transparent)]
    Exchange(#[from] ::katalog_lib::ipc::error::ExchangeError),
    /// Could not get runtime directory.
    #[error(transparent)]
    GetRuntimeDir(#[from] ::xdg::BaseDirectoriesError),
    /// Message could not be serialized.
    #[error(transparent)]
    SerializeMessage(#[from] ::katalog_lib::ipc::error::SerializeMessageError),
}

/// Install a game using provided config.
///
/// # Errors
/// If the application is not running
/// or the message cannot be successfully sent.
#[expect(clippy::future_not_send, reason = "ipc library is not send")]
pub async fn install_game(
    config: InstallerConfig,
    xdg: &BaseDirectories,
) -> Result<(), InstallError> {
    // match IpcSender::connect(xdg, CHANNEL_NAME_APP).await {
    //     Ok(conn) => conn.post(config).await.map_err(InstallError::Post),
    //     Err(err) => Err(InstallError::Connect(ConnectError::new_boxed(err, config))),
    // }

    let path = xdg.get_runtime_directory()?.join(APP_SOCKET);

    ::katalog_lib::ipc::exchange(
        &path,
        Message {
            key: "install",
            body: config,
        }
        .serialized()?,
        b"install.response",
        Some(b"install.err"),
    )
    .await?;

    Ok(())
}

/// Could not get ids of running games.
#[derive(Debug, ::thiserror::Error)]
pub enum GetRunningError {
    /// Exchange with ipc daemon failed.
    #[error(transparent)]
    Exchange(#[from] ::katalog_lib::ipc::error::ExchangeError),
    /// Could not get runtime directory.
    #[error(transparent)]
    GetRuntimeDir(#[from] ::xdg::BaseDirectoriesError),
    /// Response could not be deserialized.
    #[error(transparent)]
    DeserializeResponse(#[from] ::katalog_lib::ipc::error::DeserializeMessageError),
}

/// Get process ids of running games.
///
/// # Errors
/// If the daemon is not running
/// or the message cannot be successfully sent.
#[expect(clippy::future_not_send, reason = "ipc library is not send")]
pub async fn get_running_games(xdg: &BaseDirectories) -> Result<Children, GetRunningError> {
    let path = xdg.get_runtime_directory()?.join(DAEMON_SOCKET);

    let response = ::katalog_lib::ipc::exchange(
        &path,
        Message {
            key: "children",
            body: "",
        }
        .sealed(),
        b"children.response",
        Some(b"children.err"),
    )
    .await?
    .body_deserialized()?;

    Ok(response)
}
