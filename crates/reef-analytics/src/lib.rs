//! Behavioural analytics that need relationships between transactions: pass-through, mule hubs, fan-out, loop closure
//! and round-trip cycles. The engine runs the cheap ones inline; [`worker::Worker`] runs the expensive ones
//! (loops, fan-out, graph cycles) off the payment path, fed by an event stream and answering with
//! [`message::FindingMsg`]s.
pub mod history;
pub mod message;
pub mod typology;
pub mod worker;
