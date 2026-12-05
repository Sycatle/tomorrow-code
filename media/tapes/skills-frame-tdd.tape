# Tomorrow Skills in tmrw: /frame sizes a request and asks the one decision, then /tdd delivers
# the first ticket red, green, committed. record.sh fills the @…@ fields.
Output "@OUT@"
Set Shell "bash"
Set FontFamily "JetBrains Mono"
Set FontSize 16
Set LineHeight 1.25
Set Width 1200
Set Height 760
Set Padding 28
Set Framerate 30
Set TypingSpeed 55ms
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

Sleep 500ms
Type "tmrw"
Sleep 300ms
Enter
Wait+Screen@30s /accept edits/
# The composer takes keys a moment after it shows.
Sleep 1.2s
Type "/tomorrow-skills:frame add a late fee to unpaid invoices"
Sleep 600ms
Enter
Wait+Screen@60s /accept the recommendation/
Sleep 2s
Enter
Wait+Screen@60s /test-first\?/
Sleep 2.5s
Type "/tomorrow-skills:tdd #16"
Sleep 500ms
Enter
Wait+Screen@90s /Next: #17/
Sleep 3s
