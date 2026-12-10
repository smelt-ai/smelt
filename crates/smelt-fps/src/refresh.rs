//! 从平台接口读取窗口所在显示器的刷新周期；无法确认时返回 `None`（不猜 60Hz）。

use std::time::Duration;

use gpui::PlatformDisplay;

pub(crate) fn display_refresh_rate(display: &dyn PlatformDisplay) -> Option<Duration> {
    platform::refresh_rate(display)
}

// 0 和 1 表示平台/驱动无固定刷新率（如 ProMotion 或硬件默认），过滤掉。
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn period_from_hertz(hertz: f64) -> Option<Duration> {
    (hertz > 1.).then(|| Duration::from_secs_f64(1. / hertz))
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use core_graphics::display::{CGDirectDisplayID, CGDisplay};

    pub(super) fn refresh_rate(display: &dyn PlatformDisplay) -> Option<Duration> {
        let id: u64 = display.id().into();
        let mode = CGDisplay::new(id as CGDirectDisplayID).display_mode()?;
        period_from_hertz(mode.refresh_rate())
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use super::*;
    use windows::{Win32::Graphics::Gdi::*, core::*};

    pub(super) fn refresh_rate(display: &dyn PlatformDisplay) -> Option<Duration> {
        let id: u64 = display.id().into();
        let monitor = HMONITOR(id as _);

        let mut info = MONITORINFOEXW {
            monitorInfo: MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFOEXW>() as u32,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: `info` is a local MONITORINFOEXW whose `cbSize` is its own size, so the call
        // fills the EX layout; an invalid monitor only makes the call fail.
        if !unsafe { GetMonitorInfoW(monitor, &mut info as *mut _ as *mut MONITORINFO) }.as_bool() {
            return None;
        }

        let mut mode = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let device = PCWSTR(info.szDevice.as_ptr());
        // SAFETY: `device` points at `info.szDevice`, NUL-terminated and alive; `mode` is local
        // with `dmSize` set.
        if !unsafe { EnumDisplaySettingsW(device, ENUM_CURRENT_SETTINGS, &mut mode) }.as_bool() {
            return None;
        }
        period_from_hertz(mode.dmDisplayFrequency as f64)
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use std::{collections::HashMap, sync::OnceLock};
    use uuid::Uuid;
    use wayland_client::{
        Connection, Dispatch, Proxy as _, QueueHandle, WEnum,
        protocol::{wl_output, wl_registry},
    };

    // Wayland 对象 id 按连接独立，跨连接按 GPUI 同款 output name → UUID v5 匹配。
    pub(super) fn refresh_rate(display: &dyn PlatformDisplay) -> Option<Duration> {
        let uuid = display.uuid().ok()?;
        outputs().get(&uuid).copied()
    }

    fn outputs() -> &'static HashMap<Uuid, Duration> {
        static OUTPUTS: OnceLock<HashMap<Uuid, Duration>> = OnceLock::new();
        OUTPUTS.get_or_init(|| query_outputs().unwrap_or_default())
    }

    fn query_outputs() -> Option<HashMap<Uuid, Duration>> {
        let connection = Connection::connect_to_env().ok()?;
        let mut queue = connection.new_event_queue();
        let handle = queue.handle();
        let _registry = connection.display().get_registry(&handle, ());

        let mut state = State::default();
        // 第一次收 globals，第二次收各 wl_output 回调事件。
        queue.roundtrip(&mut state).ok()?;
        queue.roundtrip(&mut state).ok()?;
        Some(state.rates)
    }

    #[derive(Default)]
    struct State {
        pending: HashMap<u32, (Option<String>, Option<Duration>)>,
        rates: HashMap<Uuid, Duration>,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for State {
        fn event(
            _: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            _: &(),
            _: &Connection,
            handle: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
                && interface == wl_output::WlOutput::interface().name
            {
                // wl_output v4 才下发 Name 事件。
                if version >= 4 {
                    registry.bind::<wl_output::WlOutput, _, _>(name, 4, handle, ());
                }
            }
        }
    }

    impl Dispatch<wl_output::WlOutput, ()> for State {
        fn event(
            state: &mut Self,
            output: &wl_output::WlOutput,
            event: wl_output::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            let id = output.id().protocol_id();
            match event {
                wl_output::Event::Name { name } => {
                    state.pending.entry(id).or_default().0 = Some(name);
                }
                wl_output::Event::Mode { flags, refresh, .. } => {
                    let current = matches!(flags, WEnum::Value(mode) if mode.contains(wl_output::Mode::Current));
                    if current && refresh > 0 {
                        state.pending.entry(id).or_default().1 =
                            Some(Duration::from_nanos(1_000_000_000_000 / refresh as u64));
                    }
                }
                wl_output::Event::Done => {
                    if let Some((Some(name), Some(rate))) = state.pending.remove(&id) {
                        state
                            .rates
                            .insert(Uuid::new_v5(&Uuid::NAMESPACE_DNS, name.as_bytes()), rate);
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
mod platform {
    use super::*;

    pub(super) fn refresh_rate(_display: &dyn PlatformDisplay) -> Option<Duration> {
        None
    }
}
