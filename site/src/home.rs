use wasm_bindgen_futures::{JsFuture, spawn_local};
use yew::prelude::*;

use sockel::{
    Button, ButtonVariant, Card, CardGrid, Cluster, CodeSnippet, Gap, GridSize, Inset, SectionHead,
    Stack,
};

use crate::{GITHUB, class};

const INSTALL: &str = "curl -fsSL https://udoprog.github.io/stuva/install.sh | sh";
const FROM_SOURCE: &str = "cargo install --locked stuva";

/// The strengths, as the crate docs give them.
const STRENGTHS: &[(&str, &str)] = &[
    (
        "Works with what is already there",
        "Projects do not have to do anything to be supported. stuva takes GitHub repositories, URLs and local archives, and figures out the name, the version and what to install from them.",
    ),
    (
        "Does not break what it installs",
        "Archives are unpacked as they are into a directory of their own, so programs still find their libraries and data. Programs, manual pages, completions, icons and desktop entries are then exposed in the XDG directories.",
    ),
    (
        "Explains itself",
        "If stuva can't tell how to install an archive it changes nothing, and shows what is in it along with what it could and could not figure out.",
    ),
    (
        "Keeps versions side by side",
        "Updating keeps the previous version, and stuva use switches between them.",
    ),
    (
        "Notices changes",
        "The size and checksum of every file is stored when it is installed, so stuva verify can tell if anything is no longer what was in the archive.",
    ),
    (
        "Cleans up after itself",
        "Downloaded archives are only kept for what is installed and the last few installations.",
    ),
];

struct Demo {
    title: &'static str,
    about: &'static str,
    transcript: &'static str,
    chapter: (&'static str, &'static str),
}

/// Sessions taken from the manual's chapters, which explain them.
const DEMOS: &[Demo] = &[
    Demo {
        title: "Install from releases",
        about: "Name a GitHub repository, and stuva picks the file that is for your platform. Several are worked on at the same time.",
        transcript: "> stuva install BurntSushi/ripgrep@14.1.0 sharkdp/fd
✓ Installed fd 10.5.2 (fd)
✓ Installed ripgrep 14.1.0 (rg)",
        chapter: ("packages", "Managing packages"),
    },
    Demo {
        title: "Stay up to date",
        about: "Update everything that was installed from GitHub, and switch back if the new version does not work out.",
        transcript: "> stuva update
✓ Installed ripgrep 16.0.0, up from 14.1.0 (rg)
> stuva use ripgrep@14.1.0
· using ripgrep 14.1.0",
        chapter: ("packages", "Managing packages"),
    },
    Demo {
        title: "See what is in an archive",
        about: "Find out how something would be installed, or why it can't be.",
        transcript: "> stuva inspect sharkdp/fd
fd-v10.5.2-x86_64-unknown-linux-gnu.tar.gz
  name      fd (from the name of the archive)
  version   10.5.2 (from the tag of the release)
  platform  x86_64-linux-gnu
  strategy  flat",
        chapter: ("strategies", "How archives are installed"),
    },
];

#[function_component]
fn CopyButton(props: &CopyProps) -> Html {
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
        <Button {onclick}>{ *label }</Button>
    }
}

#[derive(Properties, PartialEq)]
struct CopyProps {
    text: AttrValue,
}

#[function_component]
pub fn Home() -> Html {
    html! {
        <main class={class::HOME}>
            <section class={class::HERO}>
                <Stack gap={Gap::Loose}>
                    <h1 class={class::HERO_TITLE}>{ "Install release archives into your home directory" }</h1>
                    <p class={class::LEAD}>
                        { "Many projects publish a .tar.gz, .zip, .tar.xz or .tar.zst with everything they need \
                           in it. stuva unpacks those, makes what is in them available, and updates them when \
                           there is a new release. It does not need root, and the name is Swedish for \
                           \"to stow\"." }
                    </p>
                    <Cluster>
                        <Button variant={ButtonVariant::Primary} href="#/manual/">{ "Read the manual" }</Button>
                        <Button href="#install">{ "Install" }</Button>
                        <Button variant={ButtonVariant::Ghost} href={GITHUB}>{ "GitHub" }</Button>
                    </Cluster>
                </Stack>
            </section>

            <section class={class::SECTION}>
                <Stack gap={Gap::Loose}>
                    <SectionHead title={html! { "Why stuva" }} />
                    <CardGrid size={GridSize::Wide}>
                        { for STRENGTHS.iter().map(|(title, text)| html! {
                            <Card tag="li" gap={Gap::Snug}>
                                <strong>{ *title }</strong>
                                <p class={class::MUTED}>{ *text }</p>
                            </Card>
                        }) }
                    </CardGrid>
                </Stack>
            </section>

            <section class={class::SECTION}>
                <Stack gap={Gap::Loose}>
                    <SectionHead title={html! { "See it work" }} />
                    <div class={class::DEMOS}>
                        { for DEMOS.iter().map(|demo| html! {
                            <Card gap={Gap::Tight} inset={Inset::Compact}>
                                <strong>{ demo.title }</strong>
                                <p class={class::MUTED}>{ demo.about }</p>
                                <CodeSnippet code={demo.transcript} class={class::TERMINAL} />
                                <a href={format!("#/manual/{}", demo.chapter.0)}>
                                    { format!("{} →", demo.chapter.1) }
                                </a>
                            </Card>
                        }) }
                    </div>
                </Stack>
            </section>

            <section class={class::SECTION} id="install">
                <Stack gap={Gap::Loose} flush=true>
                    <SectionHead title={html! { "Install" }} />
                    <p>
                        { "On Linux and macOS, install the latest release into " }
                        <code>{ "~/.local/bin" }</code>
                        { ":" }
                    </p>
                    <Cluster nowrap=true class={class::COMMAND}>
                        <CodeSnippet code={INSTALL} class={classes!(class::TERMINAL, sockel::class::GROW)} />
                        <CopyButton text={INSTALL} />
                    </Cluster>
                    <p class={class::MUTED}>
                        { "Set " }<code>{ "STUVA_INSTALL_DIR" }</code>{ " to install elsewhere, or " }
                        <code>{ "STUVA_VERSION" }</code>
                        { " to pin a release tag. There are also .rpm and .deb packages among the " }
                        <a href={format!("{GITHUB}/releases")}>{ "releases" }</a>
                        { "." }
                    </p>
                    <p>{ "Or install from crates.io with Cargo:" }</p>
                    <Cluster nowrap=true class={class::COMMAND}>
                        <CodeSnippet code={FROM_SOURCE} class={classes!(class::TERMINAL, sockel::class::GROW)} />
                        <CopyButton text={FROM_SOURCE} />
                    </Cluster>
                    <p>
                        <a href="#/manual/installing">{ "Installing stuva →" }</a>
                    </p>
                </Stack>
            </section>
        </main>
    }
}
