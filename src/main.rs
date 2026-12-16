//! The command line of stuva, all of which is in the library.

use std::process::ExitCode;

use clap::Parser;
use fanfare::App;
use stuva::{Opts, System, Ui};

fn main() -> ExitCode {
    let opts = Opts::parse();

    let app = App::builder("stuva")
        .flags(opts.flags())
        .errors(stuva::errors())
        .start();

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => return app.end(Err::<(), _>(error)),
    };

    let system = System::current();

    let code = runtime.block_on(app.run_async(async move |scope| {
        let ui = Ui::new(&scope);
        let ok = stuva::run(opts, &system, &scope, &ui).await?;
        Ok::<_, stuva::Error>(if ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        })
    }));

    // What still blocks after Ctrl-C is not waited for.
    runtime.shutdown_background();
    code
}
