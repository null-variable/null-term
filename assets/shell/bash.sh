# Given as --rcfile, which bash ignores in login shells. Reads what a login shell would instead.
if [[ -r /etc/profile ]]; then
    source /etc/profile
fi
for _null_term_file in ~/.bash_profile ~/.bash_login ~/.profile; do
    if [[ -r $_null_term_file ]]; then
        source "$_null_term_file"
        break
    fi
done
unset _null_term_file

_null_term_prompt() {
    # The user's own prompt commands come next and may show it.
    local status=$?
    [[ $PWD == *[[:cntrl:]]* ]] || printf '\e]7;file://%s\a' "${PWD//\%/%25}"
    # The last command ended, and a prompt starts. Without PS0, where its output starts is unknown.
    [[ $PS0 != '\e]133;C\a'* ]] || printf '\e]133;D;%s\a\e]133;A\a' $status
    _null_term_history=$(HISTTIMEFORMAT= builtin history 1)
    return $status
}
# Says which command runs. Not every command enters the history, and then the last entry is an older
# one, still the same as at the prompt.
_null_term_command() {
    local entry text
    entry=$(HISTTIMEFORMAT= builtin history 1)
    [[ $entry != "$_null_term_history" && $entry =~ ^\ *[0-9]+[*\ ]\ (.*)$ ]] || return
    text=${BASH_REMATCH[1]}
    text=${text//\%/%25}
    text=${text//;/%3B}
    text=${text//$'\n'/%0A}
    text=${text//$'\t'/%09}
    [[ -z $text || $text == *[[:cntrl:]]* ]] || printf '\e]133;C;cmdline_url=%s\a' "$text"
}
# Shown before a command runs, since bash 4.4.
if ((BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1] >= 404)); then
    # The command comes separately, because the terminal ignores sequences that are too long.
    PS0='\e]133;C\a$(_null_term_command)'$PS0
fi
# In an array, this is the first element.
PROMPT_COMMAND="_null_term_prompt${PROMPT_COMMAND:+; $PROMPT_COMMAND}"
