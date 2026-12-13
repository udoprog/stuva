//! Programs for Windows, with just enough in them to tell what they are and
//! what is bundled with them.

/// Where the resources are in the file, and once it is loaded.
const OFFSET: u32 = 0x200;
const ADDRESS: u32 = 0x1000;

/// What a resource goes by.
#[derive(Clone, Copy)]
pub enum Id<'a> {
    Number(u16),
    Text(&'a str),
}

/// The images of an icon by their width.
pub type Images<'a> = &'a [(u8, &'a [u8])];

/// A program for Windows on x86-64, with a title and the images of its icon by
/// their width.
pub fn windows_program(graphical: bool, title: Option<&str>, images: Images<'_>) -> Vec<u8> {
    let icon = [(Id::Number(1), images)];
    let icons = if images.is_empty() { &[] } else { &icon[..] };
    windows_program_with(graphical, title, icons)
}

/// The same with any number of icons, where those with text come first.
pub fn windows_program_with(
    graphical: bool,
    title: Option<&str>,
    icons: &[(Id<'_>, Images<'_>)],
) -> Vec<u8> {
    let mut resources = Vec::new();
    let mut groups = Vec::new();

    for (name, images) in icons {
        let mut group = words(&[0, 1, images.len() as u16]);

        for (width, data) in *images {
            let id = resources.len() as u16 + 1;
            group.extend([*width, *width, 0, 0]);
            group.extend(words(&[1, 32]));
            group.extend((data.len() as u32).to_le_bytes());
            group.extend(words(&[id]));
            resources.push((3, Id::Number(id), data.to_vec()));
        }

        groups.push((14, *name, group));
    }

    resources.extend(groups);

    if let Some(title) = title {
        resources.push((16, Id::Number(1), version(title)));
    }

    let section = directory(&resources);

    let mut out = vec![0; OFFSET as usize];
    let mut put = |at: usize, data: &[u8]| out[at..at + data.len()].copy_from_slice(data);

    put(0, b"MZ");
    put(0x3c, &64u32.to_le_bytes());

    put(64, b"PE\0\0");
    put(68, &words(&[0x8664, 1]));
    put(84, &words(&[240, 0x22]));

    // The optional header.
    put(88, &words(&[0x20b]));
    put(88 + 68, &words(&[if graphical { 2 } else { 3 }]));
    put(88 + 108, &16u32.to_le_bytes());

    let size = (section.len() as u32).to_le_bytes();

    if !resources.is_empty() {
        put(88 + 112 + 16, &ADDRESS.to_le_bytes());
        put(88 + 112 + 20, &size);
    }

    // The only section.
    put(328, b".rsrc\0\0\0");
    put(336, &size);
    put(340, &ADDRESS.to_le_bytes());
    put(344, &size);
    put(348, &OFFSET.to_le_bytes());

    out.extend(section);
    out
}

fn words(words: &[u16]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

/// The parts of the version information that matter.
fn version(title: &str) -> Vec<u8> {
    let text = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<_>>();
    let value = if title.is_empty() {
        vec![]
    } else {
        text(title)
    };

    let mut out = vec![0, value.len() as u16, 1];
    out.extend(text("FileDescription"));
    out.resize(out.len().next_multiple_of(2), 0);
    out.extend(value);
    out.resize(out.len().next_multiple_of(2), 0);

    // Whatever comes after it.
    out.extend([44, 6, 1]);
    out.extend(text("FileVersion"));
    words(&out)
}

/// Lay out resources, which are sorted by their type and id.
fn directory(resources: &[(u16, Id<'_>, Vec<u8>)]) -> Vec<u8> {
    /// Set for what leads to another table, and for ids which lead to text.
    const NESTED: u32 = 1 << 31;

    let table = |entries: &[(u32, u32)]| {
        let texts = entries.iter().filter(|(id, _)| id & NESTED != 0).count();
        let mut out = vec![0; 12];
        out.extend(words(&[texts as u16, (entries.len() - texts) as u16]));

        for (id, at) in entries {
            out.extend(id.to_le_bytes());
            out.extend(at.to_le_bytes());
        }

        out
    };

    let mut kinds = resources.iter().map(|r| r.0).collect::<Vec<_>>();
    kinds.dedup();

    // Tables of every type, then of languages, then what those lead to, then
    // the data and at last the text of ids.
    let mut kind_at = 16 + 8 * kinds.len() as u32;
    let languages = kind_at + 16 * kinds.len() as u32 + 8 * resources.len() as u32;
    let entries = languages + 24 * resources.len() as u32;
    let mut data_at = entries + 16 * resources.len() as u32;
    let texts_at = data_at + resources.iter().map(|r| r.2.len() as u32).sum::<u32>();
    let mut texts = Vec::new();

    let ids = resources.iter().map(|r| match r.1 {
        Id::Number(id) => u32::from(id),
        Id::Text(text) => {
            let at = texts_at + texts.len() as u32;
            let text = text.encode_utf16().collect::<Vec<_>>();
            texts.extend(words(&[text.len() as u16]));
            texts.extend(words(&text));
            NESTED | at
        }
    });
    let ids = ids.collect::<Vec<_>>();

    let mut root = Vec::new();
    let mut tables = Vec::new();

    for kind in &kinds {
        let ids = (0..)
            .zip(resources.iter().zip(&ids))
            .filter(|(_, (r, _))| r.0 == *kind)
            .map(|(i, (_, id))| (*id, NESTED | (languages + 24 * i)))
            .collect::<Vec<_>>();

        root.push((u32::from(*kind), NESTED | kind_at));
        kind_at += 16 + 8 * ids.len() as u32;
        tables.extend(table(&ids));
    }

    let mut out = table(&root);
    out.extend(tables);

    for i in 0..resources.len() as u32 {
        out.extend(table(&[(0x409, entries + 16 * i)]));
    }

    for (_, _, data) in resources {
        for value in [ADDRESS + data_at, data.len() as u32, 0, 0] {
            out.extend(value.to_le_bytes());
        }

        data_at += data.len() as u32;
    }

    out.extend(resources.iter().flat_map(|r| r.2.clone()));
    out.extend(texts);
    out
}
