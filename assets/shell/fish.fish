# Found through XDG_DATA_DIRS, which is put back for the programs fish runs.
if set -q NULL_TERM_XDG_DATA_DIRS
    set -gx XDG_DATA_DIRS $NULL_TERM_XDG_DATA_DIRS
    set -e NULL_TERM_XDG_DATA_DIRS
else
    set -e XDG_DATA_DIRS
end

function __null_term_prompt --on-event fish_prompt
    string match -qr '[[:cntrl:]]' -- "$PWD"
    or printf '\e]7;file://%s\a' (string replace -a % %25 -- "$PWD")
end
