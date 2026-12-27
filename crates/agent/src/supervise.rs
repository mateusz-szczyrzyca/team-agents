//! `agent supervise --name NAME`: the loop of a configured supervisor. It subscribes to the daemon's supervisor socket,
//! collects the events that wake the supervisor, and starts a model run for them within its limits.

mod run;
mod socket;

#[cfg(test)]
mod tests;
