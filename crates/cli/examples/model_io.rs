//! Prints the inputs and outputs of ONNX models: `cargo run -p headshot-cli --example
//! model_io -- models/restore/*.onnx`.

fn main() -> anyhow::Result<()> {
    for path in std::env::args().skip(1) {
        println!("{path}\n{}\n", headshot_core::model_io(path.as_ref())?);
    }
    Ok(())
}
