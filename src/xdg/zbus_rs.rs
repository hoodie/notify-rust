use crate::{error::*, notification::Notification, xdg};
use futures_lite::stream::StreamExt;
use zbus::{names::OwnedUniqueName, MatchRule};

use super::bus::NotificationBus;
use crate::response::{NotificationResponse, ResponseHandler};

pub mod bus;
mod handle;

pub use handle::ZbusNotificationHandle;

/// The sender of the bus's own signals.
const DBUS_NAME: &str = "org.freedesktop.DBus";

async fn send_notification_via_connection(
    notification: &Notification,
    id: u32,
    connection: &zbus::Connection,
) -> Result<(u32, Option<OwnedUniqueName>)> {
    send_notification_via_connection_at_bus(notification, id, connection, Default::default()).await
}

/// Returns the notification's id, and the unique name of the server that gave it.
async fn send_notification_via_connection_at_bus(
    notification: &Notification,
    id: u32,
    connection: &zbus::Connection,
    bus: NotificationBus,
) -> Result<(u32, Option<OwnedUniqueName>)> {
    let reply = connection
        .call_method(
            Some(bus.into_name()),
            xdg::NOTIFICATION_OBJECTPATH,
            Some(xdg::NOTIFICATION_INTERFACE),
            "Notify",
            &(
                &notification.appname,
                id,
                &notification.icon,
                &notification.summary,
                &notification.body,
                &notification.actions,
                crate::hints::hints_to_map(notification),
                i32::from(notification.timeout),
            ),
        )
        .await?;
    let id = reply.body().deserialize()?;
    let server = reply.header().sender().map(|name| name.to_owned().into());
    Ok((id, server))
}

pub async fn connect_and_send_notification(
    notification: &Notification,
) -> Result<ZbusNotificationHandle> {
    let bus = notification.bus.clone();
    connect_and_send_notification_at_bus(notification, bus).await
}

pub(crate) async fn connect_and_send_notification_at_bus(
    notification: &Notification,
    bus: NotificationBus,
) -> Result<ZbusNotificationHandle> {
    let connection = zbus::Connection::session().await?;
    let inner_id = notification.id.unwrap_or(0);
    let (id, server) =
        send_notification_via_connection_at_bus(notification, inner_id, &connection, bus).await?;

    Ok(ZbusNotificationHandle::new(
        id,
        server,
        connection,
        notification.clone(),
    ))
}

pub async fn get_capabilities_at_bus(bus: NotificationBus) -> Result<Vec<String>> {
    let connection = zbus::Connection::session().await?;
    let info: Vec<String> = connection
        .call_method(
            Some(bus.into_name()),
            xdg::NOTIFICATION_OBJECTPATH,
            Some(xdg::NOTIFICATION_INTERFACE),
            "GetCapabilities",
            &(),
        )
        .await?
        .body()
        .deserialize()?;
    Ok(info)
}

pub async fn get_capabilities() -> Result<Vec<String>> {
    get_capabilities_at_bus(Default::default()).await
}

pub async fn get_server_information_at_bus(bus: NotificationBus) -> Result<xdg::ServerInformation> {
    let connection = zbus::Connection::session().await?;
    let info: xdg::ServerInformation = connection
        .call_method(
            Some(bus.into_name()),
            xdg::NOTIFICATION_OBJECTPATH,
            Some(xdg::NOTIFICATION_INTERFACE),
            "GetServerInformation",
            &(),
        )
        .await?
        .body()
        .deserialize()?;

    Ok(info)
}

pub async fn get_server_information() -> Result<xdg::ServerInformation> {
    get_server_information_at_bus(Default::default()).await
}

/// Listens for the `ActionInvoked(UInt32, String)` Signal.
///
/// No need to use this, check out `Notification::show_and_wait_for_action(FnOnce(action:&str))`
pub async fn handle_action(id: u32, func: impl ResponseHandler) {
    let connection = zbus::Connection::session().await.unwrap();
    let proxy = zbus::fdo::DBusProxy::new(&connection).await.unwrap();
    let name = xdg::NOTIFICATION_DEFAULT_BUS.try_into().unwrap();
    let server = proxy.get_name_owner(name).await.ok();
    wait_for_action_signal(&connection, id, server.as_ref(), func).await;
}

/// Waits for `server` to tell what became of the notification. Returns without calling `handler`
/// if `server` leaves the bus: no other program can answer for it.
async fn wait_for_action_signal(
    connection: &zbus::Connection,
    id: u32,
    server: Option<&OwnedUniqueName>,
    handler: impl ResponseHandler,
) {
    let Some(server) = server else { return };

    let action_signal_rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(xdg::NOTIFICATION_INTERFACE)
        .member("ActionInvoked")
        .build()
        .unwrap();

    let proxy = zbus::fdo::DBusProxy::new(connection).await.unwrap();
    proxy.add_match_rule(action_signal_rule).await.unwrap();

    let close_signal_rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(xdg::NOTIFICATION_INTERFACE)
        .member("NotificationClosed")
        .build()
        .unwrap();
    proxy.add_match_rule(close_signal_rule).await.unwrap();

    let server_left_rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(DBUS_NAME)
        .member("NameOwnerChanged")
        .arg(0, server.as_str())
        .build()
        .unwrap();
    proxy.add_match_rule(server_left_rule).await.unwrap();

    // One stream for the whole wait: a server may send several signals at once,
    // and a message that arrives while no stream exists is dropped.
    let mut stream = zbus::MessageStream::from(connection);

    // It may have left before the rule above was in place. The bus's reply is read from the stream:
    // awaited here, it would never come once unread signals fill the stream's queue.
    let has_owner = zbus::Message::method_call("/org/freedesktop/DBus", "NameHasOwner")
        .destination(DBUS_NAME)
        .interface(DBUS_NAME)
        .build(&server.as_str())
        .unwrap();
    if connection.send(&has_owner).await.is_err() {
        return;
    }
    let has_owner = has_owner.primary_header().serial_num();

    while let Ok(Some(msg)) = stream.try_next().await {
        let header = msg.header();
        if header.reply_serial() == Some(has_owner)
            && header.sender().is_some_and(|sender| sender == DBUS_NAME)
        {
            match msg.body().deserialize() {
                Ok(false) => break,
                _ => continue,
            }
        }
        if let zbus::message::Type::Signal = header.message_type() {
            // A match rule does not hold back a signal addressed to this connection.
            match header.sender() {
                Some(sender) if sender == server => {}
                Some(sender) if sender == DBUS_NAME => {
                    match msg.body().deserialize::<(String, String, String)>() {
                        Ok((name, _, new_owner))
                            if name == server.as_str() && new_owner.is_empty() =>
                        {
                            break
                        }
                        _ => continue,
                    }
                }
                _ => continue,
            }
            match header.member() {
                Some(name) if name == "ActionInvoked" => {
                    match msg.body().deserialize::<(u32, String)>() {
                        Ok((nid, action)) if nid == id => {
                            let response = if action == "default" {
                                NotificationResponse::Default
                            } else {
                                NotificationResponse::Action(action)
                            };
                            handler.call(&response);
                            break;
                        }
                        _ => {}
                    }
                }
                Some(name) if name == "NotificationClosed" => {
                    match msg.body().deserialize::<(u32, u32)>() {
                        Ok((nid, reason)) if nid == id => {
                            handler.call(&NotificationResponse::Closed(reason.into()));
                            break;
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }
}
