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
    return $status
}
# Shown before a command runs, since bash 4.4.
if ((BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1] >= 404)); then
    PS0='\e]133;C\a'$PS0
fi
# In an array, this is the first element.
PROMPT_COMMAND="_null_term_prompt${PROMPT_COMMAND:+; $PROMPT_COMMAND}"
