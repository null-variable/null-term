# Passed on the command line after the profile has run. Contains no double quotes, to survive that.
$Global:__NullTermPrompt = $function:prompt
function Global:prompt {
    # First, as the user's prompt may show whether the last command failed.
    $text = & $Global:__NullTermPrompt
    $location = $ExecutionContext.SessionState.Path.CurrentLocation
    if ($location.Provider.Name -eq 'FileSystem' -and $location.ProviderPath -notmatch '\p{Cc}') {
        $path = $location.ProviderPath.Replace('%', '%25')
        if ($env:OS -eq 'Windows_NT') {
            $path = '/' + $path.Replace('\', '/')
        }
        $Host.UI.Write([char]27 + ']7;file://' + $path + [char]7)
    }
    $text
}
