# The hero: a prompt, the agent reads the code, edits it, runs the tests green and sums up.
# record.sh fills the @…@ fields and plays it once per theme.
Output "@OUT@"
Set Shell "bash"
Set FontFamily "JetBrains Mono"
Set FontSize 16
Set LineHeight 1.25
Set Width 1200
Set Height 700
Set Padding 28
Set Framerate 30
Set TypingSpeed 70ms
Set CursorBlink false
Set Theme @THEME@

Hide
Type "exec @ENTER@ bash"
Enter
Wait /invoice-api/
Type "clear"
Enter
Sleep 300ms
Show

Sleep 600ms
Type "tmrw"
Sleep 300ms
Enter
Wait+Screen@30s /accept edits/
# The composer takes keys a moment after it shows.
Sleep 1.2s
Type "fix the failing tests"
Sleep 500ms
Enter
Wait+Screen@60s /All 4 tests pass/
Sleep 3s
