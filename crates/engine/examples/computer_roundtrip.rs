//! Proves the loop closes: a coordinate read out of a screenshot, sent back as
//! a move, lands where the next screenshot says it does.
//!
//! This is the one claim no unit test can make, because it needs a real display
//! server and a real pointer. It moves the cursor and puts it back, and clicks
//! nothing, so it is safe to run on a machine someone is using.

use zeron_proto::computer_use::{ComputerAction, ComputerActionRequest};

#[tokio::main]
async fn main() {
    let computer = zeron_engine::computer_use::ComputerUse::new();
    let permissions = computer.permissions();
    if let Some(blocked) = permissions.blocking_message() {
        println!("cannot run: {blocked}");
        return;
    }

    let before = computer.screenshot(None).await.expect("first screenshot");
    let (Some(home_x), Some(home_y)) = (before.cursor_x, before.cursor_y) else {
        println!("the screenshot did not report a cursor, so there is nothing to check");
        return;
    };
    println!(
        "display {} is {}x{}px, pointer at {home_x},{home_y}",
        before.display_id, before.width, before.height
    );

    // A quarter in from the top-left: on-screen on any display, and nowhere
    // near a menu bar or a dock.
    let target_x = f64::from(before.width) / 4.0;
    let target_y = f64::from(before.height) / 4.0;

    let outcome = computer
        .run(
            &ComputerActionRequest {
                display_id: Some(before.display_id),
                settle_ms: Some(120),
                actions: vec![ComputerAction::Move {
                    x: target_x,
                    y: target_y,
                }],
            },
            None,
        )
        .await
        .expect("move");

    let after = outcome.shot.expect("a move is verified by a screenshot");
    let (Some(x), Some(y)) = (after.cursor_x, after.cursor_y) else {
        println!("the pointer vanished from the second screenshot");
        return;
    };

    let off_by = (f64::from(x) - target_x).hypot(f64::from(y) - target_y);
    println!("asked for {target_x:.0},{target_y:.0}, landed on {x},{y} — off by {off_by:.1}px");

    computer
        .run(
            &ComputerActionRequest {
                display_id: Some(before.display_id),
                settle_ms: None,
                actions: vec![ComputerAction::Move {
                    x: f64::from(home_x),
                    y: f64::from(home_y),
                }],
            },
            None,
        )
        .await
        .expect("put the pointer back");

    // A couple of pixels is rounding between points and the framebuffer. More
    // than that means the mapping is wrong and every click will miss.
    if off_by <= 2.0 {
        println!("round trip holds");
    } else {
        println!("MAPPING IS OFF: clicks will miss by {off_by:.0}px");
    }
}
