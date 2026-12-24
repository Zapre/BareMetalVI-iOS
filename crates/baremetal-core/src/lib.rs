//! Shared plumbing for every baremetal crate and tool.
//!
//! * [`autorelease`]: autorelease pools for the threads that have none.
//! * [`config`]: where the user's files live (never inside the repository).
//! * [`policy`]: the runtime half of rule #1, refusing to write
//!   game-derived data into the source tree.
//! * [`pool_runs`]: what becomes of the GPU's views of title pool pages no shader used lately.
//! * [`live_table`]: names for the numbers a tool attached to the running app reads.
//! * [`logging`]: one tracing setup for all binaries.
//! * [`owner_mark`]: the marks of whoever plays, for the traces that write what they know of that moment.
//! * [`switch`]: on/off `BAREMETAL_*` environment switches (`env_on!`).
//! * [`stripe`]: the GPU side's account of its writes, for the system layer's stripe watch.
//! * [`switches`]: the registry of every `BAREMETAL_*` switch (`docs/switches.md`).
//! * [`trace_counters`]: counters one crate keeps for another's trace.
//! * [`warm`]: pipeline descriptions kept across runs and made again early.
//! * [`world_step`]: the longest step of the title's world in a frame that is really in force.

pub mod autorelease;
pub mod config;
pub mod fast_hash;
pub mod fault_frame;
pub mod fault_scan;
pub mod live_table;
pub mod logging;
pub mod owner_mark;
pub mod policy;
pub mod pool_runs;
pub mod progress;
pub mod sandbox;
pub mod spans;
pub mod stripe;
pub mod switch;
pub mod switches;
pub mod title_memory;
pub mod title_pages;
pub mod together;
pub mod trace_counters;
pub mod warm;
pub mod world_step;

pub use config::Config;
pub use policy::{PolicyError, ensure_outside_repo};
pub use switch::{env_flag, env_on};
