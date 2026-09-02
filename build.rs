//! Puts the icon inside the executable, where Windows looks for it.
//!
//! Explorer, a shortcut, the Start menu and the installer all take the icon from the executable's
//! own resources rather than from any file beside it, so this is the only way an installed Emilio
//! is not a blank page in a list. The window's own icon is a separate thing, set at startup.

fn main() {
    // The resource compiler is a Windows tool and the resources are a Windows idea. Everywhere
    // else this is a build script that does nothing.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    println!("cargo:rerun-if-changed=assets/images/emilio.ico");

    winresource::WindowsResource::new()
        .set_icon("assets/images/emilio.ico")
        .compile()
        .expect("the icon should go into the executable");
}
