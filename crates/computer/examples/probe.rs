//! Read-only check that the platform layer sees the desktop: permission
//! state, cursor location, and the front few windows. Posts no input.
//!
//! `cargo run -p zeron-computer --example probe`

fn main() {
    println!(
        "accessibility: {:?}",
        zeron_computer::accessibility_permission()
    );
    match zeron_computer::cursor_position() {
        Ok((x, y)) => println!("cursor: {x:.1}, {y:.1}"),
        Err(error) => println!("cursor: {error}"),
    }
    match zeron_computer::windows() {
        Ok(windows) => {
            println!("{} windows on screen", windows.len());
            for window in windows
                .iter()
                .filter(|window| window.is_ordinary())
                .take(12)
            {
                println!(
                    "  {:<24} {:<38} pid {:<6} {:.0},{:.0} {:.0}x{:.0}",
                    window.app,
                    window.title.chars().take(36).collect::<String>(),
                    window.pid,
                    window.x,
                    window.y,
                    window.width,
                    window.height
                );
            }
        }
        Err(error) => println!("windows: {error}"),
    }
}
