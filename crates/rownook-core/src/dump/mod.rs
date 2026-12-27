//! A dump that is used as if it were a database. Its rows are copied into files of `SQLite` that nobody else can read and
//! that are gone afterwards. The dump itself is only read.

mod changes;
mod collate;
mod copy;
mod define;
mod load;
mod open;
mod read;
mod own;
mod remarks;
mod save;
mod tokens;
mod typed;
mod value;

pub(crate) use copy::connect;
pub use copy::Dump;
pub use open::remove_leftovers;
pub(crate) use remarks::remarks;
pub use changes::Summary;
pub use save::Saved;
pub(crate) use typed::literal;
