//! Tamlil: which microphone "Default Microphone" means when the system default is a
//! Bluetooth headset (macOS). Opening a headset's microphone drops its sound to call
//! quality (one channel, 16 kHz), so the Mac's own microphone is used instead. A
//! microphone the user picked by name never comes through here.

use super::AudioDevice;

/// What is known about the default microphone and the machine.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct Situation {
    default_is_bluetooth: bool,
    /// Another app (a call) has the headset microphone open: its sound is in call
    /// quality already, and it is the microphone closest to the user.
    default_in_use: bool,
    /// The built-in microphone is cut off in hardware while the lid is closed.
    lid_closed: bool,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn prefer_built_in(s: &Situation) -> bool {
    s.default_is_bluetooth && !s.default_in_use && !s.lid_closed
}

/// The microphone to record from when the user left the choice to the app. Falls back
/// to `default` whenever anything cannot be read.
pub fn for_recording(default: AudioDevice) -> AudioDevice {
    #[cfg(target_os = "macos")]
    if let Some(name) = macos::built_in_instead() {
        log::info!("🎤 '{}' is Bluetooth; recording from '{}' so its sound keeps full quality", default.name, name);
        return AudioDevice::new(name, super::DeviceType::Input);
    }
    default
}

#[cfg(target_os = "macos")]
mod macos {
    use super::{prefer_built_in, Situation};
    use cidre::core_audio::{Device, DeviceTransportType, PropSelector, System};

    pub(super) fn built_in_instead() -> Option<String> {
        let default = System::default_input_device().ok()?;
        let transport = default.transport_type().ok()?;
        let default_is_bluetooth =
            transport == DeviceTransportType::BLUETOOTH || transport == DeviceTransportType::BLUETOOTH_LE;
        if !default_is_bluetooth {
            return None;
        }
        let situation = Situation { default_is_bluetooth, default_in_use: in_use(&default), lid_closed: lid_closed() };
        if !prefer_built_in(&situation) {
            return None;
        }
        built_in_microphone()
    }

    fn in_use(device: &Device) -> bool {
        device.prop::<u32>(&PropSelector::DEVICE_IS_RUNNING_SOMEWHERE.global_addr()).is_ok_and(|v| v != 0)
    }

    pub(super) fn built_in_microphone() -> Option<String> {
        System::devices().ok()?.into_iter().find_map(|device| {
            let built_in = device.transport_type().is_ok_and(|t| t == DeviceTransportType::BUILT_IN);
            let records = device.input_stream_cfg().is_ok_and(|cfg| cfg.number_buffers() > 0);
            (built_in && records).then(|| device.name().ok().map(|n| n.to_string())).flatten()
        })
    }

    /// Desktop Macs have no such key and count as open.
    fn lid_closed() -> bool {
        std::process::Command::new("/usr/sbin/ioreg")
            .args(["-r", "-k", "AppleClamshellState", "-d", "1"])
            .output()
            .is_ok_and(|out| String::from_utf8_lossy(&out.stdout).contains("\"AppleClamshellState\" = Yes"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_headset_is_replaced_only_when_that_keeps_its_sound() {
        let idle_headset = Situation { default_is_bluetooth: true, default_in_use: false, lid_closed: false };
        assert!(prefer_built_in(&idle_headset));
        assert!(!prefer_built_in(&Situation { default_in_use: true, ..idle_headset }), "already in call quality");
        assert!(!prefer_built_in(&Situation { lid_closed: true, ..idle_headset }), "built-in is cut off");
        assert!(!prefer_built_in(&Situation { default_is_bluetooth: false, ..idle_headset }), "wired or built-in");
    }

    /// Reads this machine's devices without opening any: `cargo test -- --ignored this_mac`.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn choice_on_this_mac() {
        let default = super::super::default_input_device().expect("a default microphone");
        println!("default: {} / built-in: {:?}", default.name, macos::built_in_microphone());
        println!("records from: {}", for_recording(default).name);
    }
}
