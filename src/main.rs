mod config;
mod layer;
mod model;
mod paint;
mod protocol;

fn main() {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() == Some("--still") {
        let path = args.next().unwrap_or_else(|| "/tmp/qd.png".into());
        if let Err(err) = paint::write_still(&path) {
            eprintln!("quickdraw: {err}");
            std::process::exit(1);
        }
        println!("{path}");
        return;
    }
    if let Err(err) = layer::run() {
        eprintln!("quickdraw: {err}");
        std::process::exit(1);
    }
}
