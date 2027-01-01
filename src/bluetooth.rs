use std::{collections::HashMap, time::Duration};

use tokio::{
    sync::mpsc::Sender,
    time::{MissedTickBehavior, interval, timeout},
};
use zbus::{Connection, OwnedVariant, fdo::ManagedObjects};

use crate::Message;

const ADAPTER: &str = "org.bluez.Adapter1";
const DEVICE: &str = "org.bluez.Device1";
const MAX_DEVICE_LABELS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bluetooth {
    pub status: BluetoothStatus,
    pub details: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BluetoothStatus {
    NoAdapter,
    Off,
    On(usize),
}

#[zbus::proxy(
    interface = "org.freedesktop.DBus.ObjectManager",
    default_service = "org.bluez",
    default_path = "/"
)]
trait BluezObjects {
    #[zbus(no_autostart)]
    fn get_managed_objects(&self) -> zbus::Result<ManagedObjects>;
}

pub async fn events(tx: Sender<Message>) {
    let mut poll = interval(Duration::from_secs(5));
    poll.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut connection: Option<Connection> = None;
    let mut previous = None;
    loop {
        tokio::select! {
            _ = tx.closed() => return,
            _ = poll.tick() => {}
        }
        let objects = timeout(Duration::from_secs(2), async {
            let bus = match &connection {
                Some(bus) => bus.clone(),
                None => {
                    let bus = Connection::system().await?;
                    connection = Some(bus.clone());
                    bus
                }
            };
            BluezObjectsProxy::new(&bus)
                .await?
                .get_managed_objects()
                .await
        })
        .await;
        let status = match objects {
            Ok(Ok(objects)) => summarize(&objects),
            _ => {
                connection = None;
                None
            }
        };
        if status != previous {
            previous = status.clone();
            if tx.send(Message::Bluetooth(status)).await.is_err() {
                return;
            }
        }
    }
}

fn summarize(objects: &ManagedObjects) -> Option<Bluetooth> {
    let interfaces = |name| {
        objects.values().filter_map(move |object| {
            object.iter().find_map(|(interface, properties)| {
                (interface.as_str() == name).then_some(properties)
            })
        })
    };
    let mut adapters = interfaces(ADAPTER).peekable();
    if adapters.peek().is_none() {
        return Some(Bluetooth {
            status: BluetoothStatus::NoAdapter,
            details: "No Bluetooth adapter".into(),
        });
    }
    let (powered, incomplete) =
        adapters.fold((false, false), |(powered, incomplete), properties| {
            let state = properties
                .get("Powered")
                .and_then(|value| bool::try_from(value).ok());
            (
                powered || state == Some(true),
                incomplete || state.is_none(),
            )
        });
    if !powered {
        return (!incomplete).then(|| Bluetooth {
            status: BluetoothStatus::Off,
            details: "Bluetooth adapters are powered off".into(),
        });
    }

    let mut connected: Vec<_> = interfaces(DEVICE)
        .filter(|properties| {
            properties
                .get("Connected")
                .and_then(|value| bool::try_from(value).ok())
                == Some(true)
        })
        .map(device_label)
        .collect();
    if connected.is_empty() {
        return Some(Bluetooth {
            status: BluetoothStatus::On(0),
            details: "Bluetooth is on. No connected devices.".into(),
        });
    }
    connected.sort_unstable();
    let count = connected.len();
    let unit = if count == 1 { "device" } else { "devices" };
    let mut details = format!("{count} connected {unit}");
    for label in connected.iter().take(MAX_DEVICE_LABELS) {
        details.push('\n');
        details.push_str(label);
    }
    if count > MAX_DEVICE_LABELS {
        details.push_str(&format!("\nand {} more", count - MAX_DEVICE_LABELS));
    }
    Some(Bluetooth {
        status: BluetoothStatus::On(count),
        details,
    })
}

fn device_label(properties: &HashMap<String, OwnedVariant>) -> String {
    let property = |name| {
        properties
            .get(name)
            .and_then(|value| <&str>::try_from(value).ok())
    };
    [property("Alias"), property("Name")]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|name| !name.is_empty() && !is_device_address(name))
        .map(|name| {
            name.chars()
                .filter(|character| !character.is_control())
                .take(80)
                .collect::<String>()
        })
        .find(|name| !name.is_empty())
        .unwrap_or_else(|| "Bluetooth device".into())
}

fn is_device_address(name: &str) -> bool {
    name.len() == 17
        && name.bytes().enumerate().all(|(index, byte)| {
            if index % 3 == 2 {
                matches!(byte, b':' | b'-')
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_adapter_state_and_connected_devices_without_addresses() {
        let mut objects = ManagedObjects::new();
        assert_eq!(summarize(&objects).unwrap().details, "No Bluetooth adapter");

        let adapter = "/org/bluez/hci0".try_into().unwrap();
        let interface = ADAPTER.try_into().unwrap();
        let mut properties = HashMap::from([("Powered".into(), false.into())]);
        objects.insert(adapter, HashMap::from([(interface, properties.clone())]));
        assert_eq!(summarize(&objects).unwrap().status, BluetoothStatus::Off);

        properties.insert("Powered".into(), true.into());
        *objects
            .values_mut()
            .next()
            .unwrap()
            .values_mut()
            .next()
            .unwrap() = properties;
        assert_eq!(summarize(&objects).unwrap().status, BluetoothStatus::On(0));

        let device = |path: &str, connected, name: &str| {
            (
                path.to_owned().try_into().unwrap(),
                HashMap::from([(
                    DEVICE.try_into().unwrap(),
                    HashMap::from([
                        ("Connected".into(), OwnedVariant::from(connected)),
                        ("Alias".into(), zbus::Str::from(name).into()),
                        (
                            "Address".into(),
                            zbus::Str::from("AA:BB:CC:DD:EE:FF").into(),
                        ),
                    ]),
                )]),
            )
        };
        objects.extend([
            device("/org/bluez/hci0/dev_a", true, "Headset"),
            device("/org/bluez/hci0/dev_b", true, "AA-BB-CC-DD-EE-FF"),
            device("/org/bluez/hci0/dev_c", false, "Mouse"),
        ]);
        let status = summarize(&objects).unwrap();
        assert_eq!(status.status, BluetoothStatus::On(2));
        assert_eq!(
            status.details,
            "2 connected devices\nBluetooth device\nHeadset"
        );
    }
}
