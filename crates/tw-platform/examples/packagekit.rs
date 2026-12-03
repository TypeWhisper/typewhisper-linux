//! Talks to PackageKit the way the app does, for testing on a distribution:
//!
//! ```sh
//! cargo run -p tw-platform --example packagekit -- backend
//! cargo run -p tw-platform --example packagekit -- repos
//! cargo run -p tw-platform --example packagekit -- resolve typewhisper-plugin-groq
//! cargo run -p tw-platform --example packagekit -- refresh
//! cargo run -p tw-platform --example packagekit -- install typewhisper-plugin-groq
//! cargo run -p tw-platform --example packagekit -- remove typewhisper-plugin-groq
//! ```

use tw_platform::packagekit::{Filter, PackageKit, Progress, has_typewhisper_repository};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (command, names) = args.split_first().expect("a command");
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let result = async_io::block_on(run(command, &names));
    if let Err(failure) = result {
        eprintln!("failed: {failure:?}");
        std::process::exit(1);
    }
}

fn show(progress: Progress) {
    println!("progress: {progress:?}");
}

async fn run(command: &str, names: &[&str]) -> Result<(), tw_platform::packagekit::Failure> {
    let kit = PackageKit::connect().await?;
    match command {
        "backend" => println!("{:?}", kit.backend().await),
        "repos" => {
            let repos = kit.repositories().await?;
            for repo in &repos {
                println!("{} | {} | {}", repo.id, repo.description, repo.enabled);
            }
            println!("typewhisper: {}", has_typewhisper_repository(&repos));
        }
        "resolve" => {
            for filter in [Filter::Installed, Filter::Available] {
                println!("{filter:?}: {:?}", kit.resolve(names, filter).await?);
            }
        }
        "refresh" => kit.refresh(true, true, show).await?,
        "install" => {
            let found = kit.resolve(names, Filter::Available).await?;
            println!("installing {found:?}");
            kit.install(&found, show).await?;
        }
        "remove" => {
            let found = kit.resolve(names, Filter::Installed).await?;
            println!("removing {found:?}");
            kit.remove(&found, show).await?;
        }
        other => panic!("unknown command {other}"),
    }
    Ok(())
}
