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
    return $status
}
# In an array, this is the first element.
PROMPT_COMMAND="_null_term_prompt${PROMPT_COMMAND:+; $PROMPT_COMMAND}"
