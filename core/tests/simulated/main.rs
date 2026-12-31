// SPDX-License-Identifier: GPL-3.0-or-later

//! Runs the protocols against simulated keyboards.

mod ch555;
mod ch555_settings;
mod image_checks;
mod images;
mod operation;
mod release;
mod settings_record;
mod sh68f90a;
mod sim;

use flash_core::{Error, Event, KeyboardState};

use sim::{Fault, World};

fn on_replug(world: &World) -> impl FnMut(Event) + use<> {
    let world = world.clone();
    move |event| {
        if event == Event::Replug {
            world.schedule_replug(0, "1-1");
        }
    }
}

/// Pulls the cable at each request of an operation, plugs the keyboard back in, and retries.
/// The keyboard must be in the state reported by the error, and the retry must succeed.
fn pull_the_cable_at_every_request(
    new_world: &dyn Fn() -> World,
    operation: &dyn Fn(&World) -> Result<(), Error>,
    retry: &dyn Fn(&World) -> Result<(), Error>,
    expected: &dyn Fn(&World),
) {
    let world = new_world();
    operation(&world).unwrap();
    expected(&world);
    let requests = world.take_requests();

    for fault in [Fault::Before, Fault::During, Fault::After] {
        for (index, request) in requests.iter().enumerate() {
            let at = || format!("{fault:?} request {index}: {request:02X?}");
            let world = new_world();
            let before = world.flash();
            world.fail_at(index, fault);
            let result = operation(&world);
            world.clear_fault();

            let state = match &result {
                Ok(()) => KeyboardState::Written,
                Err(error) => error.keyboard,
            };
            match state {
                KeyboardState::Unchanged | KeyboardState::AlreadyInBootloader => {
                    assert!(world.flash() == before, "{}", at());
                }
                KeyboardState::Written => expected(&world),
                KeyboardState::NeedsFlash
                | KeyboardState::FirstPageIncomplete
                | KeyboardState::Unconfirmed
                | KeyboardState::Started => {}
            }

            world.replug();
            if fault == Fault::During && world.usb_id().is_none() {
                // The keyboard can only be lost while the first page is being written.
                assert_eq!(state, KeyboardState::FirstPageIncomplete, "{}", at());
                continue;
            }
            assert!(world.usb_id().is_some(), "{}", at());
            if state != KeyboardState::Written {
                retry(&world).unwrap_or_else(|error| panic!("{}: {error}", at()));
            }
            expected(&world);
        }
    }
}
