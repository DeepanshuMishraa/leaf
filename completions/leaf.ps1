# Completions for leaf. Install: add this line to your $PROFILE:
#   . /path/to/completions/leaf.ps1
# When nothing here matches, PowerShell completes file names.

Register-ArgumentCompleter -Native -CommandName leaf -ScriptBlock {
    param($wordToComplete, $commandAst, $cursorPosition)

    $commands = [ordered]@{
        'open'       = 'Read a PDF, office file, markdown file, HTML page, text file or web page'
        'docs'       = 'Read documentation by name, topic or URL'
        'play'       = 'Play a song from a link or found by name'
        'diff'       = 'Review a diff'
        'git'        = 'Review, stage and commit changes in a Git worktree'
        'pr'         = 'Pull requests and issues that concern you'
        'mr'         = 'Pull requests and issues that concern you'
        'plan'       = 'Review a plan block by block and send a verdict'
        'review'     = 'Review changes file by file and send a verdict'
        'agent'      = 'Set up agents, skills and plan review hooks'
        'extension'  = 'Manage built-in and community extensions'
        'config'     = 'Show where settings live, check them, or print examples'
        'browser'    = 'Open Terminal Browser in this pane'
        'sim'        = 'Open and drive iOS and Android simulators'
        'design'     = 'Open and check .leaf designs on a canvas'
        'board'      = 'Draw on a whiteboard with the agent'
        'whiteboard' = 'Draw on a whiteboard with the agent'
        'comments'   = 'List saved diff comments'
        'ask'        = 'Ask an open agent about selected text'
        'rex'        = 'Add or remove the Rex command palette actions'
        'voice'      = 'Show or set the voice that reads aloud'
        'voices'     = 'Pick a voice from every voice there is'
        'font'       = 'Choose a reader font'
        'agents'     = 'Pick the installed agent questions go to'
        'ui'         = 'Show or switch the dithered look'
        'version'    = 'Print the installed version'
        'upgrade'    = 'Install the newest release'
        'sponsor'    = 'Open the sponsor page in the browser'
        'sponsors'   = 'Show everyone who sponsors leaf'
    }

    $diffFlags = [ordered]@{
        '--staged' = 'Staged changes'
        '-s'       = 'Staged changes'
        '--branch' = 'This branch against its base branch'
        '-b'       = 'This branch against its base branch'
        '--inline' = 'One column, removed lines above added ones'
        '-i'       = 'One column, removed lines above added ones'
        '--base'   = 'Compare against a base'
        '--range'  = 'Revision or revision range'
        '-r'       = 'Revision or revision range'
        '--patch'  = 'Diff or patch file'
    }
    $reviewFlags = [ordered]@{
        '--wait'     = 'Block until the review is sent and print it'
        '--print'    = 'Print the review instead of sending it to the agent'
        '--reply-to' = 'Send into this Rex block'
        '--result'   = 'Write the review to this file'
    }

    $merge = { param($a, $b) $all = [ordered]@{}; foreach ($d in $a, $b) { foreach ($k in $d.Keys) { $all[$k] = $d[$k] } }; $all }

    $flags = @{
        'open'       = [ordered]@{
            '--browser'      = 'Open the file in leaf browser'
            '--reader'       = 'Open the file in the reader'
            '--database-url' = 'Open the PostgreSQL URL in DATABASE_URL'
            '--model'        = 'Open a local file as a 3D model on macOS or Linux'
            '--type'         = 'Read the file in this format, whatever its name'
            '--heading'      = 'Start at a heading in a local Markdown file'
        }
        'docs'       = [ordered]@{ '--here' = 'Read in this pane' }
        'diff'       = $diffFlags
        'plan'       = & $merge $reviewFlags ([ordered]@{ '--title' = 'Name shown for the plan' })
        'review'     = & $merge $reviewFlags $diffFlags
        'browser'    = [ordered]@{ '--webkit' = 'Use the built-in WebKit browser on macOS'; '--overlay' = 'Float a WebKit window over the Rex pane instead' }
        'board'      = [ordered]@{ '--export' = 'Save the board as a picture' }
        'whiteboard' = [ordered]@{ '--export' = 'Save the board as a picture' }
        'comments'   = [ordered]@{ '--json' = 'Machine-readable JSON' }
        'ask'        = [ordered]@{
            '--title'    = 'Document name quoted in the prompt'
            '--question' = 'Question to send with the selection'
        }
        'font'       = [ordered]@{ '--pick' = 'Show each font in open readers as you move to it' }
        'upgrade'    = [ordered]@{ '--check' = 'Only say if there is a newer release' }
        'update'     = [ordered]@{ '--check' = 'Only say if there is a newer release' }
    }

    # What `git`, `sim` and `design` do, and the flags of each action.
    $actions = @{
        'git'    = [ordered]@{
            'status'  = 'Print the worktree''s changes'
            'handoff' = 'Hand a finished task over for review'
            'propose' = 'Suggest commits from a JSON proposal on stdin'
        }
        'design' = [ordered]@{
            'new'      = 'Start a design'
            'check'    = 'List artboards, tokens and problems'
            'tree'     = 'Outline an artboard''s layers'
            'comments' = 'Print the comments written on the canvas'
            'shot'     = 'Save artboards as PNG'
        }
        'sim'    = [ordered]@{
            'install'      = 'Download the selected platform''s models'
            'list'         = 'List installed iOS and Android simulators'
            'open'         = 'Show a simulator in this pane'
            'info'         = 'Show the device and its screen size'
            'snapshot'     = 'List the screen''s elements'
            'screenshot'   = 'Save the screen'
            'tap'          = 'Tap an element or a point'
            'swipe'        = 'Swipe between two points'
            'scroll'       = 'Scroll the screen or an element'
            'type'         = 'Type on the simulator''s keyboard'
            'fill'         = 'Clear a field and type in it'
            'key'          = 'Press a key or chord'
            'button'       = 'Press a device button'
            'wait'         = 'Wait for text to appear'
            'apps'         = 'List installed apps'
            'launch'       = 'Start an installed app'
            'open-url'     = 'Open a link or deep link'
            'help'         = 'Show simulator usage'
        }
    }
    $actionFlags = @{
        'git status'      = [ordered]@{ '--json' = 'Include proposal hunk IDs in JSON' }
        'git handoff'     = [ordered]@{
            '--reply-to' = 'Agent pane ID'
            '--checks'   = 'Reported checks'
            '--message'  = 'Suggested commit message'
        }
        'design new'      = [ordered]@{ '--title' = 'The design title' }
        'design comments' = [ordered]@{ '--json' = 'Machine-readable JSON' }
        'design shot'     = [ordered]@{
            '-o'       = 'PNG file'
            '--canvas' = 'The whole canvas'
            '--light'  = 'Light theme'
            '--dark'   = 'Dark theme'
        }
        'sim install'     = [ordered]@{
            '--platform' = 'Download models for this platform'
            '--yes'      = 'Install without prompting'
        }
        'sim list'        = [ordered]@{ '--json' = 'Machine-readable JSON' }
        'sim open'        = [ordered]@{
            '--overlay'            = 'Use a floating window'
            '--2d'                 = 'Show a flat screen'
            '--stay-awake'         = 'Keep the Android device awake'
            '--turn-screen-off'    = 'Turn the Android device screen off'
            '--screen-off-timeout' = 'Android screen timeout in seconds'
            '--power-off-on-close' = 'Turn the Android device screen off on close'
            '--scrcpy-arg'         = 'Pass key=value to scrcpy'
        }
        'sim snapshot'    = [ordered]@{
            '--device' = 'Choose a device'
            '-i'       = 'Show interactive elements'
            '--diff'   = 'Show changes'
        }
    }
    foreach ($action in 'info', 'screenshot', 'tap', 'swipe', 'scroll', 'type', 'fill', 'key', 'button', 'wait', 'apps', 'launch', 'open-url') {
        $actionFlags["sim $action"] = [ordered]@{ '--device' = 'Choose a device' }
    }

    $voices = @(
        'en-US-EmmaMultilingualNeural', 'en-US-AriaNeural', 'en-US-GuyNeural',
        'en-GB-SoniaNeural', 'en-GB-RyanNeural', 'en-AU-NatashaNeural', 'en-IN-NeerjaNeural'
    )

    # The words before the one being completed.
    $words = @($commandAst.CommandElements |
        Where-Object { $_.Extent.EndOffset -lt $cursorPosition -or ($_.Extent.EndOffset -eq $cursorPosition -and $wordToComplete -eq '') } |
        ForEach-Object { $_.ToString() })
    $sub = if ($words.Count -gt 1) { $words[1] } else { $null }
    $prev = $words[-1]
    # The words after the subcommand, so `leaf agent setup` sees `setup`.
    $rest = @($words | Select-Object -Skip 2)

    $result = { param($text, $tip) [System.Management.Automation.CompletionResult]::new($text, $text, 'ParameterValue', $tip) }
    $matching = { param($items) $items | Where-Object { $_ -like "$wordToComplete*" } }

    if ($null -eq $sub) {
        foreach ($name in $commands.Keys) {
            if ($name -like "$wordToComplete*") { & $result $name $commands[$name] }
        }
        try {
            $items = leaf extension list --installed --json 2>$null | ConvertFrom-Json -ErrorAction Stop
        } catch { return }
        foreach ($item in $items) {
            if ($item.kind -eq 'community' -and $item.installed -and $item.enabled -and
                $item.id -cmatch '^[a-z][a-z0-9-]{0,63}$' -and $item.id -like "$wordToComplete*") {
                & $result $item.id 'Community extension'
            }
        }
        return
    }

    if ($sub -eq 'open' -and $rest.Count -eq 0 -and 'extensions' -like "$wordToComplete*") {
        & $result 'extensions' 'Find and manage extensions'
        [System.Management.Automation.CompletionCompleters]::CompleteFilename($wordToComplete)
        return
    }

    if ($sub -eq 'extension') {
        if ($rest.Count -eq 0) {
            & $matching @('list', 'info', 'install', 'run', 'disable', 'enable', 'remove', 'update', 'rollback', 'cleanup', 'profile', 'check', 'manage') |
                ForEach-Object { & $result $_ 'Extension command' }
            return
        }
        $action = $rest[0]
        if ($action -eq 'list' -or $wordToComplete -like '-*') {
            $options = switch ($action) {
                'list' {
                    '--json'
                    if ($rest -notcontains '--repair') { '--installed', '--offline' }
                    if ($rest -notcontains '--installed' -and $rest -notcontains '--offline') { '--repair' }
                }
                'info' { '--offline' }
                { $_ -in 'install', 'update' } { '--yes' }
            }
            & $matching $options | ForEach-Object {
                [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterName', "Extension $action")
            }
            return
        }
        if ($rest.Count -ne 1) { return }
        if ($action -eq 'profile') {
            & $matching @('standard', 'reader', 'custom') | ForEach-Object { & $result $_ 'Extension profile' }
            return
        }
        if ($action -in 'install', 'check') {
            [System.Management.Automation.CompletionCompleters]::CompleteFilename($wordToComplete) |
                Where-Object { $_.ResultType -eq 'ProviderContainer' }
        }
        if ($action -notin 'info', 'install', 'run', 'disable', 'enable', 'remove', 'update', 'rollback') { return }
        $scope = if ($action -in 'install', 'info') { '--offline' } else { '--installed' }
        try {
            $items = leaf extension list $scope --json 2>$null | ConvertFrom-Json -ErrorAction Stop
        } catch { return }
        foreach ($item in $items) {
            if ($action -eq 'install' -and $item.kind -eq 'builtin' -and $item.status -ne 'available') { continue }
            if ($action -eq 'run' -and ($item.kind -ne 'community' -or !$item.enabled -or !$item.installed)) { continue }
            if ($item.id -cmatch '^[a-z0-9][-a-z0-9_.]*$' -and $item.id -like "$wordToComplete*") {
                & $result $item.id 'Extension'
            }
        }
        return
    }

    # Values for the flag just typed.
    switch ($prev) {
        '--type' { & $matching @('md', 'rst', 'html', 'txt') | ForEach-Object { & $result $_ 'Format' }; return }
        '--base' {
            $refs = git for-each-ref --format='%(refname:short)' refs/heads refs/remotes refs/tags 2>$null
            & $matching @($refs) | ForEach-Object { & $result $_ 'Ref' }
            return
        }
        '--platform' { & $matching @('ios', 'android') | ForEach-Object { & $result $_ 'Platform' }; return }
        { $_ -in '--range', '-r', '--reply-to', '--title', '--question', '--checks', '--message', '--device', '--screen-off-timeout', '--scrcpy-arg' } { return }
    }

    $subFlags = if ($actions.ContainsKey($sub)) { $actionFlags["$sub $($rest[0])"] } else { $flags[$sub] }
    if ($wordToComplete -like '-*' -and $subFlags) {
        foreach ($flag in $subFlags.Keys) {
            if ($flag -like "$wordToComplete*") {
                [System.Management.Automation.CompletionResult]::new($flag, $flag, 'ParameterName', $subFlags[$flag])
            }
        }
        return
    }

    if ($actions.ContainsKey($sub)) {
        if ($rest.Count -eq 0) {
            foreach ($name in $actions[$sub].Keys) {
                if ($name -like "$wordToComplete*") { & $result $name $actions[$sub][$name] }
            }
            if ($sub -ne 'sim') { [System.Management.Automation.CompletionCompleters]::CompleteFilename($wordToComplete) }
        }
        return
    }

    switch ($sub) {
        'agent' {
            if ($rest.Count -eq 0) {
                & $result 'setup' 'Set up agents and plan review hooks'
                & $result 'skill' 'Print one skill for agents that take a file'
            } elseif ($rest[0] -eq 'setup' -and $wordToComplete -like '-*') {
                [System.Management.Automation.CompletionResult]::new('--yes', '--yes', 'ParameterName', 'Write without asking')
                [System.Management.Automation.CompletionResult]::new('--dry-run', '--dry-run', 'ParameterName', 'Show what would change without writing')
            } elseif ($rest[0] -eq 'skill' -and $rest.Count -eq 1) {
                & $matching @('leaf', 'leaf-plan', 'leaf-review', 'leaf-config', 'leaf-sim', 'leaf-design', 'leaf-extensions') | ForEach-Object { & $result $_ 'Skill' }
            }
        }
        { $_ -in 'rex', 'plugin' } {
            if ($rest.Count -eq 0) {
                & $result 'install' 'Add the Rex command palette actions'
                & $result 'uninstall' 'Remove the Rex command palette actions'
                & $result 'links' 'Open Markdown clicked in Rex in Leaf'
            } elseif ($rest[0] -eq 'links' -and $rest.Count -eq 1) {
                & $matching @('on', 'off') | ForEach-Object { & $result $_ 'Open Markdown clicked in Rex in Leaf' }
            }
        }
        'browser' {
            if ($rest.Count -eq 0) {
                & $matching @('bar') | ForEach-Object { & $result $_ 'The built-in WebKit address bar' }
                & $matching @('setup') | ForEach-Object { & $result $_ 'Offer to install Terminal Browser' }
            } elseif ($rest[0] -eq 'bar' -and $rest.Count -eq 1) {
                & $matching @('minimal', 'full', 'toggle') | ForEach-Object { & $result $_ 'Address bar mode' }
            }
        }
        'config' {
            if ($rest.Count -eq 0) {
                & $matching @('path') | ForEach-Object { & $result $_ 'Where settings live' }
                & $matching @('check') | ForEach-Object { & $result $_ 'Whether settings read' }
                & $matching @('keys') | ForEach-Object { & $result $_ 'Print every key table' }
                & $matching @('translate') | ForEach-Object { & $result $_ 'Print an example [translate] table' }
            }
        }
        'font' { if ($rest.Count -eq 0) { & $matching @('list', 'select', 'reset') | ForEach-Object { & $result $_ 'Font action' } } }
        'ui' { if ($rest.Count -eq 0) { & $matching @('dither', 'classic', 'toggle') | ForEach-Object { & $result $_ 'Look' } } }
        'voice' { if ($rest.Count -eq 0) { & $matching $voices | ForEach-Object { & $result $_ 'Voice' } } }
    }
}
