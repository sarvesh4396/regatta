# Records demo.gif; see the Dockerfile.
Output demo.gif
Set Shell bash
Set FontSize 20
Set Width 1100
Set Height 640
Set Padding 24
Set Theme "Catppuccin Mocha"
Set TypingSpeed 45ms

Hide
Type "cd ~/src && PS1='\[\e[36m\]~/src\[\e[0m\] $ ' && clear" Enter
Sleep 500ms
Show

Sleep 500ms
Type "regatta status" Sleep 300ms Enter
Sleep 4s
Type "regatta status -v -r api" Sleep 300ms Enter
Sleep 4s
Type "regatta pull" Sleep 300ms Enter
Sleep 4s
Hide
Type "clear" Enter
Show
Type "regatta exec -- git log --oneline -1" Sleep 300ms Enter
Sleep 4s
Type "regatta --dirty exec -- git diff --stat" Sleep 300ms Enter
Sleep 5s
