# Whether root alone can change program $1: the file, each folder above it and each link on the way.
trusted() {
    [ -f "$1" ] && [ -x "$1" ] && namei -om -- "$1" 2>/dev/null | awk '
        NR > 1 && ($2 != "root" || ($1 !~ /^l/ && (substr($1, 6, 1) == "w" || substr($1, 9, 1) == "w"))) { open = 1 }
        END { exit NR < 2 || open }'
}
