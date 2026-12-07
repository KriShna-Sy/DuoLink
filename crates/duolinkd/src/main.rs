//! duolinkd: the Duolink background service.

mod app;
mod bluetooth;
mod config;
mod control;
mod desktop;
mod discovery;
mod link;
mod log;
mod tls;
mod transfer;

use std::sync::atomic::Ordering;

fn main() {
    log::init();
    let cfg = match config::Config::load() {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("{msg}");
            std::process::exit(
                if msg.starts_with("usage") || msg.starts_with("duolinkd ") {
                    0
                } else {
                    2
                },
            );
        }
    };
    // One thread is plenty for a handful of links and keeps memory low.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    if let Err(e) = rt.block_on(run(cfg)) {
        eprintln!("duolinkd: {e}");
        std::process::exit(1);
    }
}

async fn run(cfg: config::Config) -> Result<(), String> {
    let fixed_port = cfg.tcp_port;
    let app = app::App::new(cfg)?;
    let control = control::bind(&app)
        .map_err(|e| format!("control socket {}: {e}", app.cfg.control_path.display()))?;
    let tcp = discovery::bind_tcp(fixed_port)
        .await
        .map_err(|e| format!("TCP listener: {e}"))?;
    let port = tcp.local_addr().map_err(|e| e.to_string())?.port();
    app.tcp_port.store(port, Ordering::Relaxed);
    info!(
        "{} ({}) ready on TCP {port}",
        app.cfg.device_name, app.cfg.device_id
    );

    tokio::spawn(control::serve(app.clone(), control));
    tokio::spawn(discovery::serve_tcp(app.clone(), tcp));
    let udp_app = app.clone();
    tokio::spawn(async move {
        if let Err(e) = discovery::listen_udp(udp_app).await {
            warn!("UDP discovery stopped: {e} (devices can still connect to us)");
        }
    });
    tokio::spawn(desktop::Desktop::listen_actions(app.clone()));
    tokio::spawn(discovery::redial(app.clone()));
    if app.cfg.bluetooth {
        tokio::spawn(bluetooth::run(app.clone()));
    }
    discovery::announce(&app).await;

    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|e| e.to_string())?;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
    let _ = std::fs::remove_file(&app.cfg.control_path);
    info!("stopped");
    Ok(())
}
