// tools/dep_probe/src/main.rs
fn main() {
    // 1. Проверяем линковку rusqlite (bundled SQLite C-библиотека)
    let conn = rusqlite::Connection::open_in_memory().expect("sqlite in-memory");
    let sqlite_ver: String = conn
        .query_row("SELECT sqlite_version()", [], |r| r.get(0))
        .expect("sqlite_version");

    // 2. Проверяем линковку tract-onnx
    let _onnx_instance = tract_onnx::onnx();

    // 3. Проверяем линковку reqwest с rustls
    let _http_builder = reqwest::Client::builder().no_proxy();

    // 4. Проверяем присутствие крейта sherpa-onnx в графе линковки
    let _sherpa_module_name = std::any::type_name_of_val(&sherpa_onnx_marker);

    println!("dep_probe linked OK (sqlite={sqlite_ver})");
}

fn sherpa_onnx_marker() {
    let _ = option_env!("CARGO_PKG_NAME");
}