#![windows_subsystem = "windows"]
slint::slint! {export { App, Task, Filter, TorrentRow } from "ui/main.slint";}
mod completion;
mod desktop;
#[cfg(feature = "smoke")]
mod smoke;
fn main() {
    if let Err(e) = desktop::run() {
        rfd::MessageDialog::new()
            .set_title("OFDown")
            .set_description(e)
            .show();
    }
}
