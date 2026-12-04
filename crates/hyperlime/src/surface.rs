//! Getting the next frame's surface texture, and what to do when there is
//! none.
//!
//! A window whose surface hands out no texture must not redraw again at
//! once: on macOS an occluded window (covered, on another Space, the screen
//! locked or the display asleep) gets `Occluded` for every frame, and
//! "reconfigure and redraw now" turned that into a busy loop that built a
//! frame, uploaded it and created new swapchain buffers hundreds of times a
//! second until the RAM was full. So, as wgpu documents:
//!
//! - `Occluded`: skip; the window redraws when it is visible again
//!   (`WindowEvent::Occluded(false)`).
//! - `Timeout`, `Validation`: skip and try again after [`RETRY`].
//! - `Outdated`, `Lost`: reconfigure and try again, at once the first time,
//!   after [`RETRY`] while it keeps failing.

use std::time::Duration;

/// How long to wait before trying again after a failed frame.
pub const RETRY: Duration = Duration::from_millis(100);

/// A frame to draw into, or why there is none.
pub enum Acquired {
    /// Draw into this texture.
    Frame(wgpu::SurfaceTexture),
    /// No frame now; redraw after `retry` (`None`: not until something
    /// else asks, e.g. the window becomes visible).
    Skip { retry: Option<Duration> },
}

/// The outcome of `get_current_texture` without the texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Occluded,
    Timeout,
    Validation,
    Outdated,
    Lost,
}

/// For a failed acquisition: whether to reconfigure the surface and when to
/// try again. `failures` counts consecutive failures, this one included.
fn plan(status: Status, failures: u32) -> (bool, Option<Duration>) {
    match status {
        Status::Occluded => (false, None),
        Status::Timeout | Status::Validation => (false, Some(RETRY)),
        Status::Outdated | Status::Lost => (
            true,
            Some(if failures <= 1 { Duration::ZERO } else { RETRY }),
        ),
    }
}

/// Gets the next frame of `surface`, reconfiguring it with `config` when
/// wgpu asks for that. `failures` counts consecutive failed acquisitions
/// (reset by a success); keep one per surface.
pub fn acquire(
    surface: &wgpu::Surface<'_>,
    device: &wgpu::Device,
    config: &wgpu::SurfaceConfiguration,
    failures: &mut u32,
) -> Acquired {
    use wgpu::CurrentSurfaceTexture as C;
    let status = match surface.get_current_texture() {
        C::Success(t) | C::Suboptimal(t) => {
            *failures = 0;
            return Acquired::Frame(t);
        }
        C::Occluded => Status::Occluded,
        C::Timeout => Status::Timeout,
        C::Validation => Status::Validation,
        C::Outdated => Status::Outdated,
        C::Lost => Status::Lost,
    };
    *failures = failures.saturating_add(1);
    let (configure, retry) = plan(status, *failures);
    if configure {
        surface.configure(device, config);
    }
    if *failures == 1 || failures.is_multiple_of(100) {
        crate::app_event::log_target(&format!("surface: {status:?} ({} in a row)", *failures));
    }
    Acquired::Skip { retry }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_occluded_window_waits_to_be_visible_again() {
        for n in [1, 2, 1000] {
            assert_eq!(plan(Status::Occluded, n), (false, None));
        }
    }

    #[test]
    fn timeouts_retry_later_never_at_once() {
        for s in [Status::Timeout, Status::Validation] {
            for n in [1, 2, 1000] {
                assert_eq!(plan(s, n), (false, Some(RETRY)));
            }
        }
    }

    #[test]
    fn an_outdated_surface_is_reconfigured_and_backs_off_when_it_repeats() {
        for s in [Status::Outdated, Status::Lost] {
            assert_eq!(plan(s, 1), (true, Some(Duration::ZERO)));
            assert_eq!(plan(s, 2), (true, Some(RETRY)));
            assert_eq!(plan(s, 1000), (true, Some(RETRY)));
        }
    }
}
