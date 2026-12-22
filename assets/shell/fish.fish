# Found through XDG_DATA_DIRS, which is put back for the programs fish runs.
if set -q NULL_TERM_XDG_DATA_DIRS
    set -gx XDG_DATA_DIRS $NULL_TERM_XDG_DATA_DIRS
    set -e NULL_TERM_XDG_DATA_DIRS
else
    set -e XDG_DATA_DIRS
end

function __null_term_postexec --on-event fish_postexec
    printf '\e]133;D;%s\a' $status
end

function __null_term_prompt --on-event fish_prompt
    string match -qr '[[:cntrl:]]' -- "$PWD"
    or printf '\e]7;file://%s\a' (string replace -a % %25 -- "$PWD")
    # A prompt starts. Fish 4 sends these marks too, which does no harm.
    printf '\e]133;A\a'
end

function __null_term_preexec --on-event fish_preexec
    printf '\e]133;C\a'
    # Again with the command, because the terminal ignores sequences that are too long.
    printf '\e]133;C;cmdline_url=%s\a' (string escape --style=url -- $argv[1])
end
