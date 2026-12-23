//! Copyright (c) Scott A Dixon
//!
//! The open reservations of a run, as a kit's `RunState` holds them and a port's `reserve`
//! and `settle` change them.
use battersea_model::{Failure, Reservation, Usage};
use battersea_runtime::Error;

/// Opens a reservation named `id` for `node`'s call, estimated as `estimate`, among the
/// run's `open` reservations.
pub fn open(
    open: &mut Vec<Reservation>,
    id: impl Into<String>,
    node: &str,
    estimate: Usage,
) -> Reservation {
    let reservation = Reservation {
        id: id.into(),
        node: node.into(),
        estimate,
    };
    open.push(reservation.clone());
    reservation
}

/// Closes `reservation` among the run's `open` reservations. A reservation that is not open
/// is an internal error.
pub fn close(open: &mut Vec<Reservation>, reservation: &Reservation) -> Result<(), Error> {
    let Some(position) = open.iter().position(|held| held.id == reservation.id) else {
        return Err(Error::internal(
            Failure::from("Reservation is not open.")
                .with_context("reservation", reservation.id.as_str()),
        ));
    };
    open.remove(position);
    Ok(())
}
