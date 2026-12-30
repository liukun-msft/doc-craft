Output docs/demo.gif

Require doc-craft

Set Shell "bash"
Set FontSize 16
Set Width 1120
Set Height 680
Set Padding 20
Set Theme "Catppuccin Mocha"
Set TypingSpeed 35ms

Hide
Type "cd /tmp/doc-craft-demo && export PS1='$ ' && clear"
Enter
Sleep 400ms
Show

Type "# 1. Inspect a multi-sheet Q4 Excel model in <1 ms"
Enter
Sleep 300ms
Type "doc-craft inspect q4-model.xlsx"
Enter
Sleep 1800ms

Type "# 2. Deterministically catch #DIV/0!, stale cache drift & hardcoded overrides"
Enter
Sleep 300ms
Type "doc-craft verify q4-model.xlsx"
Enter
Sleep 2600ms

Type "# 3. Catch PowerPoint EMU text overflow & overlapping shapes (zero LibreOffice)"
Enter
Sleep 300ms
Type "doc-craft verify board-deck.pptx"
Enter
Sleep 2600ms

Type "# 4. Surgically fix Excel + auto-recalc DAG formulas with --strict atomic guard"
Enter
Sleep 300ms
Type 'doc-craft edit q4-model.xlsx -o q4-model-fixed.xlsx --set Revenue!B4=160 --set "Revenue!D5==(B5-C5)/B5" --strict'
Enter
Sleep 2400ms

Type "# 5. Review semantic redline diff across values & formulas"
Enter
Sleep 300ms
Type "doc-craft diff q4-model.xlsx q4-model-fixed.xlsx"
Enter
Sleep 3000ms
