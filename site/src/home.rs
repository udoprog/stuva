use wasm_bindgen_futures::{JsFuture, spawn_local};
use yew::prelude::*;

use sockel::{Button, ButtonVariant, Cluster, Gap, Stack, TabItem, Tabs};

use crate::{GITHUB, class};

const INSTALL: &str = "curl -fsSL https://udoprog.github.io/stuva/install.sh | sh";
const CARGO: &str = "cargo install --locked stuva";

/// Colours are custom properties, which `style/_index.scss` sets.
const HOUSE: &str = include_str!("../art/house.svg");

struct Demo {
    tab: &'static str,
    title: &'static str,
    about: &'static str,
    transcript: &'static str,
    chapter: (&'static str, &'static str),
}

/// Sessions taken from the manual's chapters, which explain them.
const DEMOS: &[Demo] = &[
    Demo {
        tab: "Install",
        title: "Name it, and it's installed",
        about: "Give stuva a GitHub repository and it picks the file made for your computer. Ask for several and it works on them at the same time.",
        transcript: "> stuva install BurntSushi/ripgrep@14.1.0 sharkdp/fd
    note sharkdp/fd                Downloaded fd-v10.5.2-x86_64-unknown-linux-gnu.tar.gz (1.7 MiB in 48ms)
    note BurntSushi/ripgrep@14.1.0 Downloaded ripgrep-14.1.0-x86_64-unknown-linux-musl.tar.gz (2.4 MiB in 56ms), and verified it with its .sha256
    note sharkdp/fd                Installed fd 10.5.2 (fd)
                                     created link /home/you/.local/bin/fd
                                     created link /home/you/.local/share/bash-completion/completions/fd
                                     created link /home/you/.local/share/fish/vendor_completions.d/fd.fish
                                     created link /home/you/.local/share/man/man1/fd.1
                                     created link /home/you/.local/share/zsh/site-functions/_fd
✓   0.8s sharkdp/fd                install 1/2
    note BurntSushi/ripgrep@14.1.0 Installed ripgrep 14.1.0 (rg)
                                     created link /home/you/.local/bin/rg
                                     created link /home/you/.local/share/bash-completion/completions/rg
                                     created link /home/you/.local/share/fish/vendor_completions.d/rg.fish
                                     created link /home/you/.local/share/man/man1/rg.1
                                     created link /home/you/.local/share/zsh/site-functions/_rg
✓   1.0s BurntSushi/ripgrep@14.1.0 install 2/2
✓   1.0s stuva install · 2 ok",
        chapter: ("packages", "Managing packages"),
    },
    Demo {
        tab: "Update",
        title: "One command for every update",
        about: "See what has a newer release, then bring everything you installed from GitHub up to date.",
        transcript: "> stuva outdated
✓   0.7s ripgrep 14.1.0 from BurntSushi/ripgrep look for updates 1/2
✓   0.7s fd 10.5.2 from sharkdp/fd              look for updates 2/2
NAME     INSTALLED  LATEST
ripgrep  14.1.0     16.0.0

> stuva update
✓   0.1s fd 10.5.2 from sharkdp/fd              look for updates 1/2
✓   0.1s ripgrep 14.1.0 from BurntSushi/ripgrep look for updates 2/2
✓   0.1s stuva look for updates · 2 ok
    note Downloaded ripgrep-16.0.0-x86_64-unknown-linux-musl.tar.gz (2.1 MiB in 58ms), and verified it with its .sha256
    note Installed ripgrep 16.0.0, up from 14.1.0 (rg)
✓   0.8s stuva update ripgrep",
        chapter: ("packages#updating", "Updating"),
    },
    Demo {
        tab: "Go back",
        title: "Changed your mind? Go back",
        about: "The previous version is still there after an update, so going back to it doesn't download anything.",
        transcript: "> stuva use ripgrep@14.1.0
    note Using ripgrep 14.1.0
           version: 16.0.0 -> 14.1.0
✓   0.1s stuva switching to ripgrep 14.1.0

> stuva list
   NAME     VERSION  SOURCE
*  fd       10.5.2   github.com/sharkdp/fd
*  ripgrep  14.1.0   github.com/BurntSushi/ripgrep
   ripgrep  16.0.0   github.com/BurntSushi/ripgrep",
        chapter: (
            "packages#switching-between-versions",
            "Switching between versions",
        ),
    },
    Demo {
        tab: "Look first",
        title: "Look inside before you install",
        about: "stuva can tell you what it would do with an archive, and how it worked that out, without installing anything.",
        transcript: "> stuva inspect sharkdp/fd
fd-v10.5.2-x86_64-unknown-linux-gnu.tar.gz
  name      fd (from the name of the archive)
  version   10.5.2 (from the tag of the release)
  platform  x86_64-linux-gnu
  strategy  flat

exposes:
  /home/you/.local/bin/fd links to fd
  ...",
        chapter: ("strategies", "How archives are installed"),
    },
    Demo {
        tab: "Windows",
        title: "Only for Windows? That works too",
        about: "stuva asks first, then sets it up to run through Wine, or Proton from Steam. Your answers are remembered for updates.",
        transcript: "> stuva install skuza-oss/vodka
!   warn v0.7.6 of skuza-oss/vodka is for Windows, not x86_64-linux
?    ask install it to be run through Wine? [y/N] y
    note Downloaded vodka-win64.zip (19.4 MiB in 575ms), and verified it with SHA256SUMS.txt
?    ask add vodka-launcher to the menu of applications? [y/N] y
    note Installed vodka 0.7.6 (vodka, vodka-launcher)
           platform: default -> windows
           desktop: no -> yes
           created script /home/you/.local/bin/vodka
           created script /home/you/.local/bin/vodka-launcher
           created desktop entry /home/you/.local/share/applications/vodka-launcher.desktop
           created icon /home/you/.local/share/stuva/icons/vodka-launcher.png
✓  28.4s stuva install skuza-oss/vodka",
        chapter: ("windows", "Programs for Windows"),
    },
    Demo {
        tab: "Verify",
        title: "Know when something has changed",
        about: "stuva remembers the size and checksum of every file it installs, and can tell you which ones are no longer what they were.",
        transcript: "> stuva verify
✓   0.0s fd 10.5.2      verify 1/3
✓   0.0s ripgrep 14.1.0 verify 2/3
✓   0.0s ripgrep 16.0.0 verify 3/3
Hint: use `stuva files edit ripgrep` to choose what to keep or ignore out of what has changed
fd 10.5.2: ok
ripgrep 14.1.0: changed
  modified README.md
ripgrep 16.0.0: ok",
        chapter: ("packages#verifying", "Verifying"),
    },
];

/// What is done without stuva, for each program and each release of it.
const BY_HAND: &[&str] = &[
    "Find the file for your computer in a long list of them.",
    "Download it, unpack it, and decide where it should live.",
    "Get the program into your PATH without losing its libraries.",
    "Do the same for the manual page, the completions and the icon.",
    "Remember to do it all again for the next release.",
];

/// What `stuva inspect neovim/neovim` says is exposed.
const EXPOSED: &[(&str, &str)] = &[
    ("The program", "~/.local/bin/nvim"),
    ("Its manual page", "~/.local/share/man/man1/nvim.1"),
    (
        "Its icon",
        "~/.local/share/icons/hicolor/128x128/apps/nvim.png",
    ),
    (
        "Its desktop entry",
        "~/.local/share/applications/org.neovim.nvim.desktop",
    ),
];

const PROMISES: &[(&str, &str)] = &[
    (
        "Projects don't have to support it",
        "If there is an archive with a program for your computer in it, that is usually all stuva needs. It takes GitHub repositories, URLs and files you already have.",
    ),
    (
        "It never needs root",
        "Everything goes into your home directory, in the XDG directories where your shell and desktop already look.",
    ),
    (
        "The last version stays in the attic",
        "Updating keeps the version you had before, so there is always a way back. You decide how many to keep.",
    ),
    (
        "It says so when it doesn't know",
        "When stuva can't tell how to install something it changes nothing, and shows you what it found and what it was missing. You can have it stowed anyway, and name what to run yourself.",
    ),
    (
        "It leaves your files alone",
        "Files that something else has put in the way are not replaced unless you say so, and a failed installation is put back the way it was.",
    ),
    (
        "It cleans up after itself",
        "Old versions go after an update, and downloads are only kept for what is installed and the last few installations.",
    ),
];

#[derive(Properties, PartialEq)]
struct CommandProps {
    text: AttrValue,
}

/// A command to run, and a button that copies it.
#[function_component]
fn Command(props: &CommandProps) -> Html {
    let label = use_state(|| "Copy");

    let onclick = {
        let label = label.clone();
        let text = props.text.clone();

        Callback::from(move |_: MouseEvent| {
            let Some(window) = web_sys::window() else {
                return;
            };

            let promise = window.navigator().clipboard().write_text(&text);
            let label = label.clone();

            spawn_local(async move {
                match JsFuture::from(promise).await {
                    Ok(_) => label.set("Copied"),
                    Err(_) => label.set("Press Ctrl+C"),
                }
            });
        })
    };

    html! {
        <div class={class::COMMAND}>
            <code class={class::COMMAND_TEXT}>{ props.text.clone() }</code>
            <button type="button" class={class::COMMAND_COPY} {onclick} aria-live="polite">
                { *label }
            </button>
        </div>
    }
}

#[derive(Properties, PartialEq)]
struct TerminalProps {
    text: &'static str,
}

/// A session, coloured the way that stuva does it.
#[function_component]
fn Terminal(props: &TerminalProps) -> Html {
    let line = |line: &'static str| {
        let marked = [
            (">", class::PROMPT),
            ("✓", class::DONE),
            ("!   warn", class::PROMPT),
            ("?    ask", class::INFO),
            ("    note", class::INFO),
            ("Hint:", class::INFO),
            ("           created", class::DONE),
            ("                                     created", class::DONE),
        ]
        .into_iter()
        .find_map(|(symbol, tone)| Some((symbol, line.strip_prefix(symbol)?, tone)));

        let Some((symbol, rest, tone)) = marked else {
            return html! { <>{ line }{ "\n" }</> };
        };

        let rest = if symbol == ">" {
            html! { <b>{ rest }</b> }
        } else {
            html! { { rest } }
        };

        html! { <><span class={tone}>{ symbol }</span>{ rest }{ "\n" }</> }
    };

    html! {
        <pre class={class::TERMINAL} tabindex="0">{ for props.text.lines().map(line) }</pre>
    }
}

#[function_component]
fn Demos() -> Html {
    let selected = use_state(|| AttrValue::from(DEMOS[0].tab));

    let demo = DEMOS
        .iter()
        .find(|demo| demo.tab == selected.as_str())
        .unwrap_or(&DEMOS[0]);

    let on_change = {
        let selected = selected.clone();
        Callback::from(move |value| selected.set(value))
    };

    let tabs = DEMOS
        .iter()
        .map(|demo| TabItem::new(demo.tab, demo.tab))
        .collect::<Vec<_>>();

    html! {
        <div class={class::DEMO}>
            <Tabs {tabs} value={(*selected).clone()} {on_change} label="What stuva does"
                class={class::DEMO_TABS} />
            <div class={class::DEMO_BODY}>
                <div class={class::DEMO_ABOUT}>
                    <h3>{ demo.title }</h3>
                    <p>{ demo.about }</p>
                    <a href={format!("#/manual/{}", demo.chapter.0)}>{ demo.chapter.1 }</a>
                </div>
                <Terminal text={demo.transcript} />
            </div>
        </div>
    }
}

#[function_component]
pub fn Home() -> Html {
    html! {
        <main>
            <section class={class::HERO}>
                <div class={class::HERO_INNER}>
                    <div class={class::PITCH}>
                        <h1>
                            { "A tidy home for your " }<span>{ "command-line" }</span>{ " tools" }
                        </h1>
                        <p>
                            { "The program you want is already out there, packed in a release archive. \
                               stuva picks the right one, stows it in your home directory and keeps it \
                               up to date." }
                        </p>
                        <Command text={INSTALL} />
                        <Cluster>
                            <Button variant={ButtonVariant::Primary} href="#tour">{ "See what it does" }</Button>
                            <Button variant={ButtonVariant::Ghost} href="#/manual/">{ "Read the manual" }</Button>
                        </Cluster>
                        <small>{ "For Linux and macOS. Free and open source." }</small>
                    </div>
                    <div class={class::HOUSE}>
                        { Html::from_html_unchecked(AttrValue::Static(HOUSE)) }
                    </div>
                </div>
            </section>

            <section class={class::SECTION} id="tour">
                <h2>{ "One command in, everything in its place" }</h2>
                <Demos />
            </section>

            <section class={class::SECTION}>
                <h2>{ "Installing archives is a chore. Hand it over." }</h2>
                <div class={class::COMPARE}>
                    <div class={class::BY_HAND}>
                        <h3>{ "By hand" }</h3>
                        <ol>{ for BY_HAND.iter().map(|step| html! { <li>{ *step }</li> }) }</ol>
                    </div>
                    <div class={class::WITH_STUVA}>
                        <h3>{ "With stuva" }</h3>
                        <Terminal text={"> stuva install neovim/neovim"} />
                        <p>{ "And when there is a new release, of that or anything else:" }</p>
                        <Terminal text={"> stuva update"} />
                    </div>
                </div>
            </section>

            <section class={class::SECTION}>
                <h2>{ "Packed the way it was meant to be" }</h2>
                <div class={class::STOWED}>
                    <div>
                        <p>
                            { "Programs look for their libraries and data next to themselves, so stuva \
                               doesn't spread them out. The whole archive stays together in a directory of \
                               its own, and only what the rest of your system needs to find is linked to \
                               from outside." }
                        </p>
                        <p>
                            { "Neovim's archive for Linux has more than two thousand files in it. These \
                               are the four that you get to see." }
                        </p>
                        <a href="#/manual/strategies">{ "How archives are installed" }</a>
                    </div>
                    <dl class={class::EXPOSED}>
                        { for EXPOSED.iter().map(|(what, path)| html! {
                            <div><dt>{ *what }</dt><dd><code>{ *path }</code></dd></div>
                        }) }
                    </dl>
                </div>
            </section>

            <section class={class::SECTION}>
                <h2>{ "A guest with good manners" }</h2>
                <div class={class::PROMISES}>
                    { for PROMISES.iter().map(|(title, text)| html! {
                        <div><h3>{ *title }</h3><p>{ *text }</p></div>
                    }) }
                </div>
            </section>

            <section class={class::INSTALL} id="install">
                <div class={class::INSTALL_INNER}>
                    <div>
                        <h2>{ "Move in" }</h2>
                        <p>
                            { "There are prebuilt binaries for x86_64 Linux and Macs with Apple silicon. \
                               The script puts stuva in " }<code>{ "~/.local/bin" }</code>{ "." }
                        </p>
                        <p>
                            { "Prefer a package? There is an .rpm and a .deb with every " }
                            <a href={format!("{GITHUB}/releases")}>{ "release" }</a>
                            { ". For everything else, see " }
                            <a href="#/manual/installing">{ "Installing stuva" }</a>{ "." }
                        </p>
                    </div>
                    <Stack gap={Gap::Loose}>
                        <div>
                            <h3>{ "With the install script" }</h3>
                            <Command text={INSTALL} />
                        </div>
                        <div>
                            <h3>{ "With Cargo" }</h3>
                            <Command text={CARGO} />
                        </div>
                        <div>
                            <h3>{ "Then try it out" }</h3>
                            <Command text="stuva install sharkdp/fd" />
                        </div>
                    </Stack>
                </div>
            </section>
        </main>
    }
}
