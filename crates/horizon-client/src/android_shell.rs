use winit::platform::android::activity::AndroidApp;

#[unsafe(no_mangle)]
fn android_main(app: AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("Horizon"),
    );
    if let Err(error) = run(app) {
        log::error!("Horizon: {error}");
    }
    std::process::exit(0);
}

fn run(app: AndroidApp) -> horizon_client::Result<()> {
    let home = app
        .internal_data_path()
        .ok_or("Android supplied no application data directory")?;
    std::fs::create_dir_all(&home)?;
    std::env::set_current_dir(&home)?;
    horizon_client::logging::set_game_home(home.clone());
    horizon_client::android_runtime::install_app(app);
    horizon_client::game::show_missing_resources(&home.join("resources"))
}
