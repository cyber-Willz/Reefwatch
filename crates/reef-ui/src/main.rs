#[cfg(feature = "csr")]
fn main() {
    yew::Renderer::<reef_ui::App>::new().render();
}

#[cfg(not(feature = "csr"))]
fn main() {
    eprintln!("reef-ui is a browser app: build it with dev/build-ui.sh or dev\\build-ui.ps1 (see Reefwatch_User_Doc.md).");
}
