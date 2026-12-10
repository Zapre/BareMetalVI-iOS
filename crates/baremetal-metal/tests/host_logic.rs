//! The parts of the native host that need no GPU, run where `baremetal-gpu` itself does not build
//! (a Windows PC that makes the phone's build): the page table of the pool-offset contract and
//! which chunks of the pools are live. The files are the host's own, compiled here as they are.
#![allow(dead_code)]

#[path = "../../baremetal-gpu/src/native/addr.rs"]
mod addr;
#[path = "../../baremetal-gpu/src/native/live.rs"]
mod live;
