#[cfg(windows)]
mod demo;
#[cfg(windows)]
mod win;

#[cfg(windows)]
fn main() {
    std::process::exit(demo::main());
}

#[cfg(not(windows))]
fn main() {
    eprintln!("The private desktop demo requires Windows.");
    std::process::exit(1);
}
