fn main() {
    let args: Vec<String> = std::env::args().collect();
    std::process::exit(icon_normalizer_backend::control::main(&args));
}
