//! Audio endpoints: enumeration, default devices, change notifications
//! (`IMMNotificationClient`) and the microphone privacy setting.

use std::sync::mpsc::Sender;

use windows::core::{implement, PCWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL, STGM_READ};
use windows::Win32::System::Registry::{RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
use windows::Win32::System::Variant::VT_LPWSTR;

use crate::util::{pcwstr_to_string, take_co_string, w};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputDevice {
    pub id: String,
    pub name: String,
}

/// Wrapper of `IMMDeviceEnumerator` (create and use it on an MTA thread).
pub struct DeviceEnumerator {
    enumerator: IMMDeviceEnumerator,
}

impl DeviceEnumerator {
    pub fn new() -> windows::core::Result<Self> {
        let enumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
        Ok(Self { enumerator })
    }

    pub fn default_device(&self, flow: EDataFlow) -> windows::core::Result<IMMDevice> {
        unsafe { self.enumerator.GetDefaultAudioEndpoint(flow, eConsole) }
    }

    pub fn device(&self, id: &str) -> windows::core::Result<IMMDevice> {
        let wide = w(id);
        unsafe { self.enumerator.GetDevice(wide.pcwstr()) }
    }

    pub fn device_id(device: &IMMDevice) -> Option<String> {
        unsafe { device.GetId().ok().map(|p| take_co_string(p)) }
    }

    pub fn friendly_name(device: &IMMDevice) -> String {
        unsafe {
            let Ok(store) = device.OpenPropertyStore(STGM_READ) else { return String::new() };
            let Ok(mut value) = store.GetValue(&PKEY_Device_FriendlyName) else { return String::new() };
            let inner = &value.Anonymous.Anonymous;
            let name = if inner.vt == VT_LPWSTR { pcwstr_to_string(PCWSTR(inner.Anonymous.pwszVal.0)) } else { String::new() };
            let _ = PropVariantClear(&mut value);
            name
        }
    }

    /// Active capture endpoints, in Windows order.
    pub fn input_devices(&self) -> Vec<InputDevice> {
        let mut out = Vec::new();
        unsafe {
            let Ok(collection) = self.enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) else { return out };
            let count = collection.GetCount().unwrap_or(0);
            for i in 0..count {
                if let Ok(device) = collection.Item(i) {
                    if let Some(id) = Self::device_id(&device) {
                        out.push(InputDevice { name: Self::friendly_name(&device), id });
                    }
                }
            }
        }
        out
    }

    pub fn is_active(&self, id: &str) -> bool {
        unsafe { self.device(id).and_then(|d| d.GetState()).map(|s| s == DEVICE_STATE_ACTIVE).unwrap_or(false) }
    }

    pub fn register(&self, client: &IMMNotificationClient) -> windows::core::Result<()> {
        unsafe { self.enumerator.RegisterEndpointNotificationCallback(client) }
    }

    pub fn unregister(&self, client: &IMMNotificationClient) {
        unsafe {
            let _ = self.enumerator.UnregisterEndpointNotificationCallback(client);
        }
    }
}

/// What changed, as seen by the controller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceChange {
    DefaultOutputChanged,
    DefaultInputChanged,
    /// A device was added, removed, enabled or disabled.
    DevicesChanged,
}

/// `IMMNotificationClient` that forwards changes to the controller. The callbacks run
/// on a Windows thread and must return quickly, so they only send a message.
#[implement(IMMNotificationClient)]
pub struct NotificationClient {
    tx: std::sync::Mutex<Sender<DeviceChange>>,
}

impl NotificationClient {
    pub fn create(tx: Sender<DeviceChange>) -> IMMNotificationClient {
        NotificationClient { tx: std::sync::Mutex::new(tx) }.into()
    }

    fn send(&self, change: DeviceChange) {
        if let Ok(tx) = self.tx.lock() {
            let _ = tx.send(change);
        }
    }
}

impl IMMNotificationClient_Impl for NotificationClient_Impl {
    fn OnDeviceStateChanged(&self, _id: &PCWSTR, _state: DEVICE_STATE) -> windows::core::Result<()> {
        self.send(DeviceChange::DevicesChanged);
        Ok(())
    }

    fn OnDeviceAdded(&self, _id: &PCWSTR) -> windows::core::Result<()> {
        self.send(DeviceChange::DevicesChanged);
        Ok(())
    }

    fn OnDeviceRemoved(&self, _id: &PCWSTR) -> windows::core::Result<()> {
        self.send(DeviceChange::DevicesChanged);
        Ok(())
    }

    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _id: &PCWSTR) -> windows::core::Result<()> {
        if role == eConsole {
            if flow == eRender {
                self.send(DeviceChange::DefaultOutputChanged);
            } else if flow == eCapture {
                self.send(DeviceChange::DefaultInputChanged);
            }
        }
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _id: &PCWSTR, _key: &PROPERTYKEY) -> windows::core::Result<()> {
        Ok(())
    }
}

// MARK: - Microphone privacy

fn consent_value(root: HKEY, subkey: &str) -> Option<String> {
    let key = w(subkey);
    let name = w("Value");
    let mut buf = [0u16; 32];
    let mut size = (buf.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(root, key.pcwstr(), name.pcwstr(), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size))
    };
    if status.is_err() {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

/// True when Windows privacy settings block microphone access for desktop apps
/// (Settings › Privacy & security › Microphone). Three switches matter: the device-wide
/// one (HKLM), "Microphone access" for the user and "Let desktop apps access your
/// microphone" (`NonPackaged`).
pub fn microphone_blocked_by_privacy() -> bool {
    const BASE: &str = r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone";
    let deny = |v: Option<String>| v.is_some_and(|s| s.eq_ignore_ascii_case("Deny"));
    deny(consent_value(HKEY_LOCAL_MACHINE, BASE))
        || deny(consent_value(HKEY_CURRENT_USER, BASE))
        || deny(consent_value(HKEY_CURRENT_USER, &format!(r"{BASE}\NonPackaged")))
}
