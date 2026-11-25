slint::slint! {
    export component Placeholder inherits Window {
        in property <string> label;
        title: label;
        no-frame: true;
        background: #202a35;
        preferred-width: 480px;
        preferred-height: 120px;

        Text {
            text: root.label;
            color: #e7edf4;
            horizontal-alignment: center;
            vertical-alignment: center;
            font-size: 24px;
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let label = args.next().ok_or("usage: starship-placeholder LABEL")?;
    if args.next().is_some() {
        return Err("usage: starship-placeholder LABEL".into());
    }
    let window = Placeholder::new()?;
    window.set_label(label.into());
    window.run()?;
    Ok(())
}
