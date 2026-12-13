# Print the full path of `$1`, which is relative to the directory that this file
# is in, so that all of it can be moved to somewhere else.
stuva_find() (
    case "$0" in
    /*) file=$0 ;;
    *) file=./$0 ;;
    esac

    while [ -L "$file" ]; do
        link=$(readlink "$file") || exit

        case "$link" in
        /*) file=$link ;;
        *) file=${file%/*}/$link ;;
        esac
    done

    CDPATH= cd -P "${file%/*}/$1" && pwd -P
)
