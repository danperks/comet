//! Read-only computer-use probe: permissions, one screenshot, the window list.
//!
//! Synthesises no input, so it is safe to run on a machine someone is using.

#[tokio::main]
async fn main() {
    let computer = zeron_engine::computer_use::ComputerUse::new();
    println!("permissions: {:?}", computer.permissions());

    match computer.screenshot(None).await {
        Ok(shot) => {
            println!(
                "shot: display {} {}x{}px cursor {:?},{:?}",
                shot.display_id, shot.width, shot.height, shot.cursor_x, shot.cursor_y
            );
            println!("      {}", shot.path);
            println!(
                "      {} bytes of png, {} bytes base64",
                std::fs::metadata(&shot.path).map_or(0, |meta| meta.len()),
                shot.png_base64.as_ref().map_or(0, String::len)
            );
        }
        Err(error) => println!("shot: {error}"),
    }

    match computer.apps(None).await {
        Ok(apps) => {
            println!("{} apps with windows on this display", apps.len());
            for app in apps.iter().take(6) {
                for window in &app.windows {
                    println!(
                        "  {:<24} {:<38} {:.0},{:.0} {:.0}x{:.0}",
                        app.name, window.title, window.x, window.y, window.width, window.height
                    );
                }
            }
        }
        Err(error) => println!("apps: {error}"),
    }
}
