# Any WINEPREFIX or STEAM_COMPAT_DATA_PATH which already is set is for something
# else, so only STUVA_PREFIX changes which prefix is used.

# Nothing else is used in place of what was chosen, since that has another prefix
# without any of what the program has saved.
gone() {
    printf '%s\n' "$0: $chosen was chosen to run this with, but $1; choose another one with \`$edit\`" >&2
    exit 127
}

# What to run it with is found out every time, since it might be updated or
# moved. STUVA_WINE is `wine`, `proton`, or the path of either. So is what was
# chosen for this program, which only is used without it.
wine=${STUVA_WINE:-$chosen}

if [ -z "$wine" ] && command -v wine >/dev/null 2>&1; then
    wine=wine
fi

if [ -z "${STUVA_WINE:-}" ]; then
    case "$chosen" in
    "" | proton) ;;
    wine) command -v wine >/dev/null 2>&1 || gone "there is none in your PATH" ;;
    *) { [ -f "$chosen" ] && [ -x "$chosen" ]; } || gone "there is nothing there that can be run" ;;
    esac
fi

case "${wine:-proton}" in
proton | */proton) ;;
*)
    export WINEPREFIX="${STUVA_PREFIX:-$wine_prefix}"
    mkdir -p "$WINEPREFIX" || exit
    exec "$wine" "$program" "$@"
    ;;
esac

# `stuva wine list` looks for the same in src/wine.rs of stuva, and has to find it
# in the same order.
case "${HOME:-}" in
/*) home=${HOME%/}/ ;;
*) home= ;;
esac

case "${XDG_DATA_HOME:-}" in
/*) data=$XDG_DATA_HOME ;;
*) data=${home:+"$home.local/share"} ;;
esac

steam=

for dir in ${home:+"$home.steam/root"} ${data:+"$data/Steam"} ${home:+"$home.var/app/com.valvesoftware.Steam/.local/share/Steam"}; do
    if [ -d "$dir/steamapps" ]; then
        steam=$dir
        break
    fi
done

# Never one from PATH, where other programs go by the same name. The newest
# release goes first, then the experimental one, and then those from elsewhere.
# Packages of distributions put theirs in /usr/share/steam.
protons() {
    (
        echo /usr/share/steam
        [ -n "$steam" ] || exit 0
        printf '%s\n' "$steam"
        sed -n 's/^[[:space:]]*"path"[[:space:]]*"\(.*\)".*$/\1/p' "$steam/steamapps/libraryfolders.vdf" 2>/dev/null
    ) | while IFS= read -r library; do
        for path in "$library"/steamapps/common/Proton*/proton "$library"/compatibilitytools.d/*/proton; do
            [ -f "$path" ] || continue
            name=${path%/proton}
            name=${name##*/}

            case "$path" in
            */common/"Proton "[0-9]*) rank=3 ;;
            */common/"Proton - Experimental"/*) rank=2 ;;
            */compatibilitytools.d/*) rank=1 ;;
            *) rank=0 ;;
            esac

            printf '%s\t%s\t%s\n' "$rank" "$name" "$path"
        done
    done
}

case "$wine" in
*/proton) proton=$wine ;;
*) proton=$(protons | LC_ALL=C sort -V | tail -n 1 | cut -f 3-) ;;
esac

if [ -z "$proton" ]; then
    [ -n "${STUVA_WINE:-}" ] || [ -z "$chosen" ] || gone "there is none in Steam"
    printf '%s: this is a program for Windows, which needs Wine, or Proton from Steam, to be installed\n' "$0" >&2
    exit 127
fi

# Proton does not run without these, which Steam otherwise sets.
export STEAM_COMPAT_CLIENT_INSTALL_PATH="${STEAM_COMPAT_CLIENT_INSTALL_PATH:-$steam}"
export STEAM_COMPAT_DATA_PATH="${STUVA_PREFIX:-$proton_prefix}"
mkdir -p "$STEAM_COMPAT_DATA_PATH" || exit

if [ "$graphical" = yes ]; then
    exec "$proton" run "$program" "$@"
fi

# What programs write is lost with `run`. It is not with `runinprefix`, but that
# leaves it to others to set up the prefix, which has links to the Proton it was
# last set up by. Asking for a path does that, and nothing else of note.
prefix=$STEAM_COMPAT_DATA_PATH

if ! [ "$prefix/version" -nt "$proton" ] || ! grep -qF "${proton%/proton}/" "$prefix/config_info" 2>/dev/null; then
    "$proton" getcompatpath / >/dev/null </dev/null
fi

exec "$proton" runinprefix "$program" "$@"
