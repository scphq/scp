#[cfg(windows)]
mod access;
#[cfg(windows)]
mod cases;
#[cfg(windows)]
mod child;
#[cfg(windows)]
mod common;
#[cfg(windows)]
mod frame;
#[cfg(windows)]
mod raw;
#[cfg(windows)]
mod token;

#[cfg(windows)]
fn main() -> common::Result {
    frame::run()
}

#[cfg(not(windows))]
fn main() {
    println!("scp-pipe windows cases: NOT RUN (not Windows)");
}
