pub mod data;
pub mod defaults;
mod edit;
pub mod io;
pub mod orchestrator;

/// An edit to the config file, to be saved by a
/// [`BlockingJob`](crate::app::BlockingJob).
pub type ConfigChange = Box<dyn FnOnce(&mut data::Config) -> Result<(), String> + Send + 'static>;

#[cfg(test)]
pub mod tests;
