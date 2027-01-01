//! What a file of a website is by its name: what a server runs, what steers it, and pictures.

pub const PICTURES: [&str; 8] = ["jpg", "jpeg", "png", "gif", "ico", "webp", "bmp", "svg"];
const PROGRAMS: [&str; 8] = [
    "php", "phtml", "phar", "php3", "php4", "php5", "php7", "phps",
];

pub fn extension(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    let ending = name.rsplit_once('.').map_or("", |(_, e)| e);
    ending.to_ascii_lowercase()
}

pub fn is_program(path: &str) -> bool {
    PROGRAMS.contains(&extension(path).as_str())
}

pub fn is_picture(path: &str) -> bool {
    PICTURES.contains(&extension(path).as_str())
}

pub fn is_setting(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name == ".htaccess" || name == ".user.ini"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_known_by_the_end_of_its_name() {
        assert!(is_picture("a/b.ICO") && !is_picture("a/ico") && is_program("a.PhP5"));
        assert!(is_setting("blog/.htaccess") && !is_setting("blog/htaccess.txt"));
    }
}
