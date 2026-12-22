# Passed on the command line after the profile has run. Contains no double quotes, to survive that.
$Global:__NullTermPrompt = $function:prompt
function Global:prompt {
    $code = [int]!$?
    # The user's prompt may show whether the last command failed, so make $? say so again.
    if ($code) { Write-Error 'failed' -ErrorAction Ignore }
    $text = & $Global:__NullTermPrompt
    $location = $ExecutionContext.SessionState.Path.CurrentLocation
    if ($location.Provider.Name -eq 'FileSystem' -and $location.ProviderPath -notmatch '\p{Cc}') {
        $path = $location.ProviderPath.Replace('%', '%25')
        if ($env:OS -eq 'Windows_NT') {
            $path = '/' + $path.Replace('\', '/')
        }
        $Host.UI.Write([char]27 + ']7;file://' + $path + [char]7)
    }
    if ($Global:__NullTermReadLine) {
        # The last command ended, and a prompt starts.
        $Host.UI.Write([char]27 + ']133;D;' + $code + [char]7 + [char]27 + ']133;A' + [char]7)
    }
    $text
}
# From PSReadLine. Without it, nothing tells when a command starts.
$Global:__NullTermReadLine = $function:PSConsoleHostReadLine
if ($Global:__NullTermReadLine) {
    function Global:PSConsoleHostReadLine {
        $line = & $Global:__NullTermReadLine
        $Host.UI.Write([char]27 + ']133;C' + [char]7)
        # Again with the command, because the terminal ignores sequences that are too long.
        $text = [uri]::EscapeDataString([string]$line)
        $Host.UI.Write([char]27 + ']133;C;cmdline_url=' + $text + [char]7)
        $line
    }
}
