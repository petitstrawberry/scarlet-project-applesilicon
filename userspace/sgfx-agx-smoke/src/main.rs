#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(target_os = "scarlet")]
mod native;
#[cfg(any(target_os = "scarlet", test))]
mod draw;
#[cfg(any(target_os = "scarlet", test))]
mod presentation;
#[cfg(any(target_os = "scarlet", test))]
mod options;
#[cfg(any(target_os = "scarlet", test))]
mod scene;
#[cfg(any(target_os = "scarlet", test))]
mod sweep;

#[cfg(target_os = "scarlet")]
fn log(args: std::fmt::Arguments<'_>) {
    struct Console;
    impl std::fmt::Write for Console {
        fn write_str(&mut self, text: &str) -> std::fmt::Result {
            for byte in text.bytes() {
                // SAFETY: Scarlet bootstrap console takes one byte and retains
                // no pointer. This binary is built only for native AArch64.
                unsafe {
                    core::arch::asm!("svc #0", in("x8") 16usize, inout("x0") byte as usize => _, options(nostack));
                }
            }
            Ok(())
        }
    }
    use std::fmt::Write;
    let _ = Console.write_fmt(args);
}

#[cfg(target_os = "scarlet")]
fn main() {
    log(format_args!("SGFX_AGX_SMOKE_START\n"));
    match native::run() {
        Ok(()) => log(format_args!("SGFX_AGX_SMOKE_PASS\n")),
        Err(error) => {
            log(format_args!("SGFX_AGX_SMOKE_FAIL: {error}\n"));
            std::process::exit(1);
        }
    }
}

#[cfg(not(target_os = "scarlet"))]
fn main() {
    eprintln!("sgfx-agx-smoke requires aarch64-unknown-scarlet and a real AGX device");
    std::process::exit(2);
}
