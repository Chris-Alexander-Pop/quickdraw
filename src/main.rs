mod config;
mod haptics;
mod layer;
mod model;
mod paint;
mod pen;
mod protocol;
mod touch;

fn main() {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("--still") => {
            let path = args.next().unwrap_or_else(|| "/tmp/qd.png".into());
            if let Err(err) = paint::write_still(&path) {
                eprintln!("quickdraw: {err}");
                std::process::exit(1);
            }
            println!("{path}");
        }
        Some("--toggle") | Some("--open") => {
            if let Err(err) = pen::toggle() {
                eprintln!("quickdraw: {err}");
                std::process::exit(1);
            }
        }
        Some("--touch") => {
            if let Err(err) = touch::toggle() {
                eprintln!("quickdraw: {err}");
                std::process::exit(1);
            }
        }
        Some(other) => {
            eprintln!("quickdraw: unknown argument {other}");
            std::process::exit(2);
        }
        None => {
            if let Err(err) = layer::run() {
                eprintln!("quickdraw: {err}");
                std::process::exit(1);
            }
        }
    }
}
