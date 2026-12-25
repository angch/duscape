use ::std::thread::park_timeout;
use ::std::time;

use crate::messages::Instruction;

pub enum Event {
    PathError,
    FileDeleted,
    DeletePrepared(crate::app::PreparedDelete),
    /// Something was copied and is flashing in the title; redraw once it is due to go.
    ClipboardFlash(time::Duration),
}

use std::sync::mpsc::{Receiver, SyncSender};

pub fn handle_events(
    event_receiver: &Receiver<Event>,
    instruction_sender: &SyncSender<Instruction>,
) {
    let flash = |begin, end| {
        instruction_sender.send(begin)?;
        instruction_sender.send(Instruction::Render)?;
        park_timeout(time::Duration::from_millis(250));
        instruction_sender.send(end)?;
        instruction_sender.send(Instruction::Render)
    };
    for event in event_receiver {
        let sent = match event {
            Event::DeletePrepared(prepared) => {
                instruction_sender.send(Instruction::DeletePrepared(prepared))
            }
            Event::PathError => flash(
                Instruction::SetPathToRed,
                Instruction::ResetCurrentPathColor,
            ),
            Event::FileDeleted => {
                flash(Instruction::FlashSpaceFreed, Instruction::UnflashSpaceFreed)
            }
            Event::ClipboardFlash(duration) => {
                // A thread of its own, so that this one is not held for the length of the flash
                // and the next event is not kept waiting. The flash expires by itself (see
                // `UiEffects::clipboard_flash`); this only makes sure a frame is drawn after it.
                let instruction_sender = instruction_sender.clone();
                let _ = ::std::thread::Builder::new()
                    .name("clipboard_flash".to_string())
                    .spawn(move || {
                        ::std::thread::sleep(duration);
                        let _ = instruction_sender.send(Instruction::Render);
                    });
                continue;
            }
        };
        // A pending delete preparation can still hold the event sender after the
        // UI has stopped receiving instructions. Leave on either disconnection.
        if sent.is_err() {
            break;
        }
    }
}
