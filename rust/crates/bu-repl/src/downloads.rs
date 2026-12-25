//! Naming finished downloads. Chrome saves each as its guid, because with the site's own name a
//! second `invoice.pdf` would overwrite the first.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

const MAX_NAME_BYTES: usize = 255;

/// Gives the finished file `<dir>/<guid>` its suggested name, or `name (1).ext` when that is taken.
pub(crate) fn finish(dir: &Path, guid: &str, name: &str) -> io::Result<PathBuf> {
    let saved = dir.join(guid);
    // The page chose the name: only its last component counts.
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default().trim();
    if matches!(name, "" | "." | "..") {
        return Ok(saved);
    }
    for attempt in 0..10_000 {
        let path = dir.join(numbered(name, attempt));
        // A hard link fails when the name exists, so two downloads can never take the same one.
        match fs::hard_link(&saved, &path) {
            Ok(()) => return fs::remove_file(&saved).map(|()| path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(saved)
}

fn numbered(name: &str, attempt: usize) -> String {
    let (stem, suffix) = match name.rfind('.') {
        // A longer "extension" is part of a long name.
        Some(at) if at > 0 && name.len() - at <= 32 => name.split_at(at),
        _ => (name, ""),
    };
    let tail = match attempt {
        0 => suffix.to_owned(),
        _ => format!(" ({attempt}){suffix}"),
    };
    let mut room = stem.len().min(MAX_NAME_BYTES - tail.len());
    while !stem.is_char_boundary(room) {
        room -= 1;
    }
    format!("{}{tail}", &stem[..room])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repeated_name_never_overwrites_and_a_path_stays_inside() {
        let dir = crate::state::StateDir::create().unwrap();
        let names = [
            ("a", "invoice.txt", "invoice.txt"),
            ("b", "invoice.txt", "invoice (1).txt"),
            ("c", "../../evil.sh", "evil.sh"),
            ("d", "..", "d"),
        ];
        for (guid, suggested, expected) in names {
            fs::write(dir.path().join(guid), guid).unwrap();
            let path = finish(dir.path(), guid, suggested).unwrap();
            assert_eq!(path, dir.path().join(expected));
            assert_eq!(fs::read_to_string(path).unwrap(), guid);
        }
        let long = numbered(&format!("{}.pdf", "é".repeat(300)), 1);
        assert!(long.len() <= 255 && long.ends_with("é (1).pdf"), "{long}");
        assert!(finish(dir.path(), "missing", "x").is_err());
        fs::remove_dir_all(dir.path()).unwrap();
    }
}
