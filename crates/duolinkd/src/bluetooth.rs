//! Bluetooth fallback through BlueZ.
//!
//! The phone runs an RFCOMM service with [`SERVICE_UUID`]. We register a
//! BlueZ profile for that UUID in the client role, and ask BlueZ to connect
//! it on phones that are paired with this computer (in Bluetooth settings)
//! whenever a Duolink device has no link. BlueZ hands each connected socket
//! to `NewConnection`; from there it is the same handshake as a TCP
//! connection we opened. Bluetooth carries messages only: file payloads
//! need a LAN link, which replaces the Bluetooth one as soon as it appears.

use crate::app::{Shared, Transport};
use crate::{debug, info, warn};
use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::UnixStream;
use tokio::time::timeout;
use zbus::zvariant::{self, ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, Proxy, interface};

/// Duolink's RFCOMM service; must match `Bluetooth.SERVICE` in the Android app.
pub const SERVICE_UUID: &str = "1b6c3f6e-2f0a-4d3e-9c8d-5d0e1a7b2c41";
const PROFILE_PATH: &str = "/io/github/krishnasy/duolink/bluetooth";
/// How often to retry while a device has no link.
const RETRY: Duration = Duration::from_secs(60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// BlueZ device path -> Duolink device id, learned from each link.
type Known = Arc<Mutex<HashMap<String, String>>>;

struct Profile {
    app: Shared,
    known: Known,
}

#[interface(name = "org.bluez.Profile1")]
impl Profile {
    async fn release(&self) {}

    async fn new_connection(
        &self,
        device: OwnedObjectPath,
        fd: zvariant::OwnedFd,
        _props: HashMap<String, OwnedValue>,
    ) -> zbus::fdo::Result<()> {
        let fd: OwnedFd = fd.into();
        let std = std::os::unix::net::UnixStream::from(fd);
        std.set_nonblocking(true)
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let stream =
            UnixStream::from_std(std).map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let app = self.app.clone();
        let known = self.known.clone();
        let path = device.to_string();
        debug!("Bluetooth socket from {path}");
        tokio::spawn(async move {
            let learn: crate::link::OnAttach = Box::new(move |id: &str| {
                if let Ok(mut k) = known.lock() {
                    k.insert(path, id.to_owned());
                }
            });
            if let Err(e) =
                crate::link::dialed(app, stream, None, Transport::Bluetooth, Some(learn)).await
            {
                debug!("Bluetooth link ended: {e}");
            }
        });
        Ok(())
    }

    async fn request_disconnection(&self, _device: OwnedObjectPath) {}
}

/// Runs for the life of the daemon. Gives up quietly when there is no BlueZ.
pub async fn run(app: Shared) {
    if let Err(e) = serve(app).await {
        info!("Bluetooth unavailable ({e}); using the network only");
    }
}

async fn serve(app: Shared) -> zbus::Result<()> {
    let conn = Connection::system().await?;
    let known: Known = Arc::default();
    conn.object_server()
        .at(
            PROFILE_PATH,
            Profile {
                app: app.clone(),
                known: known.clone(),
            },
        )
        .await?;
    let manager = Proxy::new(
        &conn,
        "org.bluez",
        "/org/bluez",
        "org.bluez.ProfileManager1",
    )
    .await?;
    let mut opts: HashMap<&str, Value> = HashMap::new();
    opts.insert("Name", Value::from("Duolink"));
    opts.insert("Role", Value::from("client"));
    opts.insert("AutoConnect", Value::from(false));
    manager
        .call_method(
            "RegisterProfile",
            &(ObjectPath::try_from(PROFILE_PATH)?, SERVICE_UUID, opts),
        )
        .await?;
    info!("Bluetooth ready");

    loop {
        if app.paired_offline() > 0
            && let Err(e) = dial_all(&app, &conn, &known).await
        {
            debug!("Bluetooth: {e}");
        }
        // Wait for the retry period, or sooner if a link drops or the user refreshes.
        let _ = timeout(RETRY, app.bt_kick.notified()).await;
        // A dropped LAN link often comes back on its own within seconds.
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

/// Asks BlueZ to connect our profile on every paired phone that offers it
/// and is not already linked.
async fn dial_all(app: &Shared, conn: &Connection, known: &Known) -> zbus::Result<()> {
    let om = zbus::fdo::ObjectManagerProxy::builder(conn)
        .destination("org.bluez")?
        .path("/")?
        .build()
        .await?;
    for (path, ifaces) in om.get_managed_objects().await? {
        let Some(dev) = ifaces.get("org.bluez.Device1") else {
            continue;
        };
        let paired = dev
            .get("Paired")
            .and_then(|v| bool::try_from(v).ok())
            .unwrap_or(false);
        let offers = dev
            .get("UUIDs")
            .and_then(|v| Vec::<String>::try_from(v.try_clone().ok()?).ok())
            .is_some_and(|u| u.iter().any(|u| u.eq_ignore_ascii_case(SERVICE_UUID)));
        if !paired || !offers {
            continue;
        }
        let id = known
            .lock()
            .ok()
            .and_then(|k| k.get(path.as_str()).cloned());
        if id.is_some_and(|id| app.transport(&id).is_some()) {
            continue;
        }
        let proxy = Proxy::new(conn, "org.bluez", path.clone(), "org.bluez.Device1").await?;
        debug!("Bluetooth: connecting {}", path.as_str());
        match timeout(
            CONNECT_TIMEOUT,
            proxy.call_method("ConnectProfile", &(SERVICE_UUID,)),
        )
        .await
        {
            Ok(Ok(_)) => {}
            // Out of range or Duolink not running there: normal, try again later.
            Ok(Err(e)) => debug!("Bluetooth: {}: {e}", path.as_str()),
            Err(_) => warn!("Bluetooth: {} did not answer", path.as_str()),
        }
    }
    Ok(())
}
