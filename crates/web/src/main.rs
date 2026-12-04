//! `shell-projection-web`: serve the UI to a browser on this PC.
use shell_projection_web::{
    Handle, Server, ServerConfig,
    config::{self, Command},
};
use std::{io::Write, path::Path, time::Duration};

fn main() {
    let options = match config::parse_args(std::env::args_os().skip(1)) {
        Ok(Command::Run(options)) => options,
        Ok(Command::Help) => {
            let _ = std::io::stdout().write_all(config::USAGE.as_bytes());
            return;
        }
        Err(error) => {
            eprintln!("shell-projection-web: {error}\n\n{}", config::USAGE);
            std::process::exit(2);
        }
    };
    let paths = match config::paths() {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("shell-projection-web: {error}");
            std::process::exit(1);
        }
    };
    let runtime = match shell_projection_web::runtime() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("shell-projection-web: {error}");
            std::process::exit(1);
        }
    };
    let code = runtime.block_on(async move {
        let server = match Server::bind(ServerConfig {
            port: options.port,
            data_dir: paths.data_dir,
            app_dir_override: paths.app_dir_override,
            #[cfg(debug_assertions)]
            test_root: paths.test_root,
            limits: Default::default(),
        })
        .await
        {
            Ok(server) => server,
            Err(error) => {
                eprintln!("shell-projection-web: {error}");
                return 1;
            }
        };
        // Listen for signals before anyone can know the address.
        if let Err(error) = watch_signals(server.handle()) {
            eprintln!("shell-projection-web: cannot handle signals: {error}");
            return 1;
        }
        let url = server.url();
        if let Some(path) = &options.url_file
            && let Err(error) = write_url_file(path, &url)
        {
            eprintln!(
                "shell-projection-web: cannot write {}: {error}",
                path.display()
            );
            return 1;
        }
        // The only output: the address, once. Never log it anywhere else.
        let mut stdout = std::io::stdout().lock();
        let _ = writeln!(stdout, "Shell Projection web server: {url}");
        let _ = stdout.flush();
        drop(stdout);
        server.run().await
    });
    // Requests still running on the blocking pool are abandoned; the exit
    // sequence has already closed every session.
    runtime.shutdown_timeout(Duration::from_secs(1));
    std::process::exit(code);
}

/// A new file (never an existing one or a link), readable by this user only.
fn write_url_file(path: &Path, url: &str) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(format!("{url}\n").as_bytes())?;
    file.sync_all()
}

/// SIGINT, SIGTERM and SIGHUP start the exit sequence; another one during the
/// flush wait ends the wait.
#[cfg(unix)]
fn watch_signals(handle: Handle) -> std::io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut signals = [
        signal(SignalKind::interrupt())?,
        signal(SignalKind::terminate())?,
        signal(SignalKind::hangup())?,
    ];
    tokio::spawn(async move {
        loop {
            let [interrupt, terminate, hangup] = &mut signals;
            std::future::poll_fn(|cx| {
                for signal in [&mut *interrupt, &mut *terminate, &mut *hangup] {
                    if signal.poll_recv(cx).is_ready() {
                        return std::task::Poll::Ready(());
                    }
                }
                std::task::Poll::Pending
            })
            .await;
            handle.request_exit();
        }
    });
    Ok(())
}

#[cfg(not(unix))]
fn watch_signals(handle: Handle) -> std::io::Result<()> {
    tokio::spawn(async move {
        while tokio::signal::ctrl_c().await.is_ok() {
            handle.request_exit();
        }
    });
    Ok(())
}
