//! From a shared reel to a filed one: `worker` takes it from the queue, `download`
//! fetches it, `media` cuts it into pictures and sound, and a model describes it.

pub mod download;
pub mod files;
pub mod media;
pub mod worker;
