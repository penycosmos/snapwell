//! Optional AT-SPI hit testing; an unavailable or ambiguous provider is a normal miss.
use crate::bridge::WindowInfo;
use atspi::{
    AccessibilityConnection, CoordType, State,
    proxy::{accessible::ObjectRefExt, proxy_ext::ProxyExt},
};
use gtk::glib;
use snapwell::geometry::{Point, Rect};
use std::{collections::HashSet, time::Duration};

/// Detect one visible control in the selected window without enabling accessibility.
pub async fn detect(window: &WindowInfo, point: Point) -> Option<Rect> {
    glib::future_with_timeout(Duration::from_millis(100), detect_inner(window, point))
        .await
        .ok()
        .flatten()
}

fn coordinate_space(window: &WindowInfo) -> Option<(Rect, f64, f64)> {
    let client = Rect {
        x: window.client_x,
        y: window.client_y,
        width: window.client_width,
        height: window.client_height,
    };
    if ![client.x, client.y, client.width, client.height]
        .iter()
        .all(|value| value.is_finite())
        || client.width <= 0.0
        || client.height <= 0.0
    {
        return None;
    }
    let (scale_x, scale_y) = match window.client_type.as_str() {
        "wayland" => (1.0, 1.0),
        "x11" => (
            window.protocol_width / client.width,
            window.protocol_height / client.height,
        ),
        _ => return None,
    };
    (scale_x.is_finite() && scale_y.is_finite() && scale_x > 0.0 && scale_y > 0.0)
        .then_some((client, scale_x, scale_y))
}

fn stage_rect(
    client: Rect,
    scale_x: f64,
    scale_y: f64,
    extents: (i32, i32, i32, i32),
) -> Option<Rect> {
    let (x, y, width, height) = extents;
    if width <= 0 || height <= 0 || scale_x <= 0.0 || scale_y <= 0.0 {
        return None;
    }
    Rect {
        x: client.x + f64::from(x) / scale_x,
        y: client.y + f64::from(y) / scale_y,
        width: f64::from(width) / scale_x,
        height: f64::from(height) / scale_y,
    }
    .intersect(client)
}

async fn detect_inner(window: &WindowInfo, point: Point) -> Option<Rect> {
    let target_pid = u32::try_from(window.pid).ok().filter(|pid| *pid != 0)?;
    let (client, scale_x, scale_y) = coordinate_space(window)?;
    if !point.x.is_finite() || !point.y.is_finite() || !client.contains(point) {
        return None;
    }
    let relative_x = ((point.x - client.x) * scale_x).floor();
    let relative_y = ((point.y - client.y) * scale_y).floor();
    if relative_x > f64::from(i32::MAX) || relative_y > f64::from(i32::MAX) {
        return None;
    }
    let connection = AccessibilityConnection::new().await.ok()?;
    let bus = connection.connection();
    let root = connection.root_accessible_on_registry().await.ok()?;
    let mut application = None;
    for reference in root.get_children().await.ok()? {
        let Some(name) = reference.name_as_str() else {
            continue;
        };
        let reply = bus
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "GetConnectionUnixProcessID",
                &(name,),
            )
            .await;
        let Some(pid) = reply
            .ok()
            .and_then(|message| message.body().deserialize::<u32>().ok())
        else {
            continue;
        };
        if pid == target_pid {
            if application.is_some() {
                return None;
            }
            application = Some(reference);
        }
    }
    let application = application?;
    let application_name = application.name_as_str()?.to_owned();
    let application_proxy = application.as_accessible_proxy(bus).await.ok()?;
    let mut target = None;
    for reference in application_proxy.get_children().await.ok()? {
        if reference.name_as_str() != Some(application_name.as_str()) {
            continue;
        }
        let accessible = reference.as_accessible_proxy(bus).await.ok()?;
        if accessible.name().await.ok()? != window.title {
            continue;
        }
        let state = accessible.get_state().await.ok()?;
        if !state.contains(State::Showing) || !state.contains(State::Visible) {
            continue;
        }
        if target.is_some() {
            return None;
        }
        target = Some(reference.clone());
    }
    let mut current = target?;
    let mut visited = HashSet::new();
    let mut best = None;
    for _ in 0..32 {
        if !visited.insert(current.clone()) {
            break;
        }
        let child = {
            let accessible = current.as_accessible_proxy(bus).await.ok()?;
            let component = accessible.proxies().await.ok()?.component().await.ok()?;
            component
                .get_accessible_at_point(relative_x as i32, relative_y as i32, CoordType::Window)
                .await
                .ok()?
        };
        if child.is_null() || child == current {
            break;
        }
        if child.name_as_str() != Some(application_name.as_str()) {
            return None;
        }
        let rect = {
            let accessible = child.as_accessible_proxy(bus).await.ok()?;
            let state = accessible.get_state().await.ok()?;
            if !state.contains(State::Showing)
                || !state.contains(State::Visible)
                || state.contains(State::Defunct)
            {
                return None;
            }
            let component = accessible.proxies().await.ok()?.component().await.ok()?;
            stage_rect(
                client,
                scale_x,
                scale_y,
                component.get_extents(CoordType::Window).await.ok()?,
            )?
        };
        if !rect.contains(point) {
            return None;
        }
        best = Some(rect);
        current = child;
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_protocol_pixels_to_stage_without_screen_coordinates() {
        let client = Rect {
            x: -120.0,
            y: 40.0,
            width: 400.0,
            height: 300.0,
        };
        assert_eq!(
            stage_rect(client, 2.0, 2.0, (20, 30, 80, 60)),
            Some(Rect {
                x: -110.0,
                y: 55.0,
                width: 40.0,
                height: 30.0,
            })
        );
    }

    #[test]
    fn clips_controls_to_the_identified_client_window() {
        let client = Rect {
            x: 10.0,
            y: 20.0,
            width: 100.0,
            height: 80.0,
        };
        assert_eq!(
            stage_rect(client, 1.0, 1.0, (-10, -10, 200, 200)),
            Some(client)
        );
        assert!(stage_rect(client, 1.0, 1.0, (0, 0, 0, 1)).is_none());
        assert!(stage_rect(client, 1.0, 1.0, (200, 0, 10, 10)).is_none());
    }
}
