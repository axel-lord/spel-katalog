//! Ipc channel listener for application.

use ::katalog_lib::ipc;

use crate::Message;

/// Convert ipc messages to application messages
#[expect(clippy::future_not_send, reason = "ipc library is not send")]
pub async fn listen_ipc(tx: ::flume::Sender<Message>, xdg: ::xdg::BaseDirectories) {
    let path = match xdg.place_runtime_file("spel-katalog-ipc.sock") {
        Ok(path) => path,
        Err(err) => {
            ::log::error!("could not get or create runtime directory\n{err}");
            return;
        }
    };

    let (listen, _) = ipc::Dispatcher::builder()
        .handler(|r| {
            r.key("install").fallible("install.err").handler(
                async move |message| -> Result<_, String> {
                    let config = message.body_deserialized().map_err(|err| err.to_string())?;
                    tx.send_async(Message::Ipc(config))
                        .await
                        .map_err(|err| err.to_string())?;
                    Ok(ipc::Message {
                        key: "install.response",
                        body: "",
                    }
                    .sealed())
                },
            )
        })
        .finish()
        .listen_at(&path);

    let Err(err) = listen.await;
    ::log::error!("ipc listener stopped\n{err}");
}
