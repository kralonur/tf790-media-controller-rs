# shellcheck shell=bash
# Sourced by sd-card.sh and mkrootfs-image.sh, which define die().

# The panel ignores a font it cannot read, and the title it was meant for stays a row of boxes, so
# find out here.
check_fonts() {
    local font magic
    for font in "$@"; do
        [ -f "$font" ] || die "font not found: $font"
        case "$font" in
            *.ttf|*.otf|*.ttc) ;;
            *) die "$font is not a .ttf, .otf or .ttc file" ;;
        esac
        magic=$(head -c 4 "$font" | od -An -tx1 | tr -d ' \n')
        case "$magic" in
            00010000|4f54544f|74746366|74727565) ;;  # TrueType, OpenType, collection, Apple
            *) die "$font does not contain a TrueType or OpenType font" ;;
        esac
    done
}
