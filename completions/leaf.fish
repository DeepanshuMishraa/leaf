# Completions for leaf. Install: ln -s (pwd)/completions/leaf.fish ~/.config/fish/completions/
function __leaf_command
    set -l words (commandline -opc)
    contains -- "$words[2]" $argv
end

complete -c leaf -f
complete -c leaf -n __fish_use_subcommand -a open -d 'Read a PDF, office file, markdown file, HTML page, text file or web page'
# Any text file opens too, so every file is offered.
complete -c leaf -n '__leaf_command open' -F
complete -c leaf -n '__leaf_command open; and test (count (commandline -opc)) = 2' -a extensions -d 'Find and manage extensions'
complete -c leaf -n '__leaf_command open' -l browser -d 'Open the file in leaf browser'
complete -c leaf -n '__leaf_command open' -l reader -d 'Open the file in the reader'
complete -c leaf -n '__leaf_command open' -l database-url -d 'Open the PostgreSQL URL in DATABASE_URL'
complete -c leaf -n '__leaf_command open' -l model -d 'Open a local file as a 3D model on macOS or Linux'
complete -c leaf -n '__leaf_command open' -l type -x -a 'md rst html txt' -d 'Read the file in this format, whatever its name'
complete -c leaf -n '__leaf_command open' -l heading -x -d 'Start at a heading in a local Markdown file'
complete -c leaf -n __fish_use_subcommand -a docs -d 'Read documentation by name, topic or URL'
complete -c leaf -n '__leaf_command docs' -l here -d 'Read in this pane'
complete -c leaf -n __fish_use_subcommand -a diff -d 'Review a diff'
complete -c leaf -n __fish_use_subcommand -a git -d 'Review, stage and commit changes in a Git worktree'
complete -c leaf -n '__leaf_command git; and not __fish_seen_subcommand_from status handoff propose' -a 'status handoff propose (__fish_complete_directories)'
complete -c leaf -n '__leaf_command git; and __fish_seen_subcommand_from status' -l json -d 'Include proposal hunk IDs in JSON'
complete -c leaf -n '__leaf_command git; and __fish_seen_subcommand_from handoff' -l reply-to -x -d 'Agent pane ID'
complete -c leaf -n '__leaf_command git; and __fish_seen_subcommand_from handoff' -l checks -x -d 'Reported checks'
complete -c leaf -n '__leaf_command git; and __fish_seen_subcommand_from handoff' -l message -x -d 'Suggested commit message'
complete -c leaf -n '__leaf_command diff' -s s -l staged -d 'Staged changes'
complete -c leaf -n '__leaf_command diff' -s b -l branch -d 'This branch against its base branch'
complete -c leaf -n '__leaf_command diff' -l base -x -a '(__fish_git_branches)' -d 'Compare against a base'
complete -c leaf -n '__leaf_command diff' -s r -l range -x -d 'Revision or revision range'
complete -c leaf -n '__leaf_command diff' -l patch -r -a '(__fish_complete_suffix .diff .patch)' -d 'Diff or patch file'
complete -c leaf -n '__leaf_command diff' -s i -l inline -d 'One column, removed lines above added ones'
complete -c leaf -n '__leaf_command diff' -a '(__fish_complete_suffix .diff .patch)' -d 'Diff or patch file'
complete -c leaf -n __fish_use_subcommand -a config -d 'Show where settings live, check them, or print examples'
complete -c leaf -n '__leaf_command config; and test (count (commandline -opc)) = 2' -a path -d 'Where settings live'
complete -c leaf -n '__leaf_command config; and test (count (commandline -opc)) = 2' -a check -d 'Whether settings read'
complete -c leaf -n '__leaf_command config; and test (count (commandline -opc)) = 2' -a keys -d 'Print every key table'
complete -c leaf -n '__leaf_command config; and test (count (commandline -opc)) = 2' -a translate -d 'Print an example [translate] table'
complete -c leaf -n __fish_use_subcommand -a 'pr mr' -d 'Pull requests and issues that concern you'
complete -c leaf -n __fish_use_subcommand -a plan -d 'Review a plan block by block and send a verdict'
complete -c leaf -n '__leaf_command plan' -a '(__fish_complete_suffix .md .markdown)'
complete -c leaf -n '__leaf_command plan review' -l wait -d 'Block until the review is sent and print it'
complete -c leaf -n '__leaf_command plan review' -l print -d 'Print the review instead of sending it'
complete -c leaf -n '__leaf_command plan review' -l reply-to -x -d 'Send into this Rex block'
complete -c leaf -n '__leaf_command plan review' -l result -r -d 'Write the review to this file'
complete -c leaf -n '__leaf_command plan' -l title -x -d 'Name shown for the plan'
complete -c leaf -n __fish_use_subcommand -a review -d 'Review changes file by file and send a verdict'
complete -c leaf -n '__leaf_command review' -s s -l staged -d 'Staged changes'
complete -c leaf -n '__leaf_command review' -s b -l branch -d 'This branch against its base branch'
complete -c leaf -n '__leaf_command review' -l base -x -a '(__fish_git_branches)' -d 'Compare against a base'
complete -c leaf -n '__leaf_command review' -s r -l range -x -d 'Revision or revision range'
complete -c leaf -n '__leaf_command review' -l patch -r -a '(__fish_complete_suffix .diff .patch)' -d 'Diff or patch file'
complete -c leaf -n '__leaf_command review' -s i -l inline -d 'One column, removed lines above added ones'
complete -c leaf -n __fish_use_subcommand -a agent -d 'Set up agents, skills and plan review hooks'
complete -c leaf -n '__leaf_command agent; and not __fish_seen_subcommand_from setup skill' -a 'setup skill' -d 'Agent setup'
complete -c leaf -n '__leaf_command agent; and __fish_seen_subcommand_from setup' -l yes -s y -d 'Write without asking'
complete -c leaf -n '__leaf_command agent; and __fish_seen_subcommand_from setup' -l dry-run -s n -d 'Show what would change without writing'
complete -c leaf -n '__leaf_command agent; and __fish_seen_subcommand_from skill' -a 'leaf leaf-plan leaf-review leaf-config leaf-sim leaf-design leaf-extensions' -d 'Skill'
complete -c leaf -n __fish_use_subcommand -a browser -d 'Open Terminal Browser in this pane'
complete -c leaf -n '__leaf_command browser' -l webkit -d 'Use the built-in WebKit browser on macOS'
complete -c leaf -n '__leaf_command browser' -l overlay -d 'Float a WebKit window over the Rex pane instead'
complete -c leaf -n '__leaf_command browser; and not __fish_seen_subcommand_from bar setup' -a bar -d 'The built-in WebKit address bar'
complete -c leaf -n '__leaf_command browser; and not __fish_seen_subcommand_from bar setup' -a setup -d 'Offer to install Terminal Browser'
complete -c leaf -n '__leaf_command browser; and __fish_seen_subcommand_from bar; and test (count (commandline -opc)) = 3' -a 'minimal full toggle' -d 'Address bar mode'
complete -c leaf -n __fish_use_subcommand -a ask -d 'Ask an open agent about selected text'
complete -c leaf -n '__leaf_command ask' -l title -x -d 'Document name quoted in the prompt'
complete -c leaf -n '__leaf_command ask' -l question -x -d 'Question to send with the selection'
complete -c leaf -n __fish_use_subcommand -a rex -d 'Add or remove the Rex command palette actions'
complete -c leaf -n '__leaf_command rex plugin; and not __fish_seen_subcommand_from install uninstall links' -a 'install uninstall links' -d 'Rex plugin'
complete -c leaf -n '__leaf_command rex plugin; and __fish_seen_subcommand_from links; and test (count (commandline -opc)) = 3' -a 'on off' -d 'Open Markdown clicked in Rex in Leaf'
complete -c leaf -n __fish_use_subcommand -a agents -d 'Pick the installed agent questions go to'
complete -c leaf -n __fish_use_subcommand -a font -d 'Choose a reader font'
complete -c leaf -n '__leaf_command font; and not __fish_seen_subcommand_from list select reset --pick' -a 'list select reset --pick'
complete -c leaf -n __fish_use_subcommand -a play -d 'Play a song from a link or found by name'
complete -c leaf -n '__leaf_command play' -F -d 'Link, words or audio file'
complete -c leaf -n __fish_use_subcommand -a voice -d 'Show or set the voice that reads aloud'
complete -c leaf -n '__leaf_command voice' -a 'en-US-EmmaMultilingualNeural en-US-AriaNeural en-US-GuyNeural en-GB-SoniaNeural en-GB-RyanNeural en-AU-NatashaNeural en-IN-NeerjaNeural' -d 'Voice'
complete -c leaf -n __fish_use_subcommand -a voices -d 'Pick a voice from every voice there is'
complete -c leaf -n __fish_use_subcommand -a design -d 'Open and check .leaf designs on a canvas'
complete -c leaf -n '__leaf_command design; and not __fish_seen_subcommand_from new check tree comments shot' -a 'new check tree comments shot'
complete -c leaf -n '__leaf_command design' -F -a '(__fish_complete_suffix .leaf)'
complete -c leaf -n '__leaf_command design; and __fish_seen_subcommand_from new' -l title -r -d 'The design title'
complete -c leaf -n '__leaf_command design; and __fish_seen_subcommand_from comments' -l json -d 'Machine-readable JSON'
complete -c leaf -n '__leaf_command design; and __fish_seen_subcommand_from shot' -s o -r -F -d 'PNG file'
complete -c leaf -n '__leaf_command design; and __fish_seen_subcommand_from shot' -l canvas -d 'The whole canvas'
complete -c leaf -n '__leaf_command design; and __fish_seen_subcommand_from shot' -l light -d 'Light theme'
complete -c leaf -n '__leaf_command design; and __fish_seen_subcommand_from shot' -l dark -d 'Dark theme'
complete -c leaf -n __fish_use_subcommand -a 'board whiteboard' -d 'Draw on a whiteboard with the agent'
complete -c leaf -n '__fish_use_subcommand; or __leaf_command board whiteboard' -F -a '(__fish_complete_suffix .excalidraw)'
complete -c leaf -n '__leaf_command board whiteboard' -l export -r -F -a '(__fish_complete_suffix .png; __fish_complete_suffix .svg)' -d 'Save the board as a picture'
complete -c leaf -n __fish_use_subcommand -a comments -d 'List saved diff comments'
complete -c leaf -n '__leaf_command comments' -l json -d 'Machine-readable JSON'
complete -c leaf -n __fish_use_subcommand -a ui -d 'Show or switch the dithered look'
complete -c leaf -n '__leaf_command ui; and test (count (commandline -opc)) = 2' -a 'dither classic toggle' -d 'Look'
complete -c leaf -n __fish_use_subcommand -a version -d 'Print the installed version'
complete -c leaf -n __fish_use_subcommand -a upgrade -d 'Install the newest release'
complete -c leaf -n '__leaf_command upgrade update' -l check -d 'Only say if there is a newer release'
complete -c leaf -n __fish_use_subcommand -a sponsor -d 'Open the sponsor page in the browser'
complete -c leaf -n __fish_use_subcommand -a sponsors -d 'Show everyone who sponsors leaf'

function __leaf_extension
    set -l words (commandline -opc)
    test "$words[2]" = extension; or return 1
    if not set -q argv[1]
        not set -q words[3]
    else
        contains -- "$words[3]" $argv
    end
end
function __leaf_extension_ids
    command -q leaf; or return
    command -q jq; or return
    set -l words (commandline -opc)
    set -l action run
    test "$words[2]" = extension; and set action $words[3]
    set -l scope --installed
    contains -- $action install info; and set scope --offline
    command leaf extension list $scope --json 2>/dev/null | jq -r --arg action "$action" '
        .[] | select($action != "install" or .kind != "builtin" or .status == "available")
            | select($action != "run" or (.installed and .enabled and .kind == "community"))
            | .id | select(test("^[a-z0-9][-a-z0-9_.]*$"))' 2>/dev/null
end
complete -c leaf -n __fish_use_subcommand -a '(__leaf_extension_ids)' -d 'Community extension'
complete -c leaf -n __fish_use_subcommand -a extension -d 'Manage built-in and community extensions'
complete -c leaf -n __leaf_extension -a 'list info install run disable enable remove update rollback cleanup profile check manage'
complete -c leaf -n '__leaf_extension list; and not __fish_seen_argument -l repair' -l installed -d 'Only installed extensions'
complete -c leaf -n '__leaf_extension list' -l json -d 'Machine-readable JSON'
complete -c leaf -n '__leaf_extension list; and not __fish_seen_argument -l installed -l offline' -l repair -d 'Replace a damaged catalog with a verified download'
complete -c leaf -n '__leaf_extension list info; and not __fish_seen_argument -l repair' -l offline -d 'Use only local data'
complete -c leaf -n '__leaf_extension install update' -l yes -d 'Do not ask for confirmation'
complete -c leaf -n '__leaf_extension profile; and test (count (commandline -opc)) = 3' -a 'standard reader custom'
complete -c leaf -n '__leaf_extension install check; and test (count (commandline -opc)) = 3' -a '(__fish_complete_directories)'
complete -c leaf -n '__leaf_extension info install run disable enable remove update rollback; and test (count (commandline -opc)) = 3' -a '(__leaf_extension_ids)'

# `leaf sim <action>`: check positions, so a diff ref named `sim` or an app
# named `install` isn't taken for a command. `--device` can come before the
# action, as `leaf sim` accepts it anywhere.
function __leaf_sim_words
    set -l words (commandline -opc)
    test (count $words) -ge 2; and test "$words[2]" = sim; or return 1
    set -l skip 0
    for word in $words[3..-1]
        if test $skip = 1
            set skip 0
        else if test "$word" = --device
            set skip 1
        else if not string match -q -- '--device=*' $word
            echo $word
        end
    end
    # A trailing `--device` still waits for its value.
    test $skip = 0
end
function __leaf_sim_action
    set -l words (__leaf_sim_words); or return 1
    test (count $words) -ge 1; and contains -- $words[1] $argv
end
function __leaf_sim_needs_action
    set -l words (__leaf_sim_words); or return 1
    test (count $words) -eq 0
end
complete -c leaf -n __fish_use_subcommand -a sim -d 'Open and drive iOS and Android simulators'
complete -c leaf -n __leaf_sim_needs_action -a 'install list open info snapshot screenshot tap swipe scroll type fill key button wait apps launch open-url help'
complete -c leaf -n '__leaf_sim_action install' -l platform -x -a 'ios android' -d 'Download models for this platform'
complete -c leaf -n '__leaf_sim_action install' -s y -l yes -d 'Install without prompting'
complete -c leaf -n '__leaf_sim_action open' -l overlay -d 'Use a floating window'
complete -c leaf -n '__leaf_sim_action open' -l 2d -d 'Show a flat screen'
complete -c leaf -n '__leaf_sim_action open' -l stay-awake -d 'Keep the Android device awake'
complete -c leaf -n '__leaf_sim_action open' -l turn-screen-off -d 'Turn the Android device screen off'
complete -c leaf -n '__leaf_sim_action open' -l screen-off-timeout -x -d 'Android screen timeout in seconds'
complete -c leaf -n '__leaf_sim_action open' -l power-off-on-close -d 'Turn the Android device screen off on close'
complete -c leaf -n '__leaf_sim_action open' -l scrcpy-arg -x -d 'Pass key=value to scrcpy'
complete -c leaf -n '__leaf_sim_action list' -l json -d 'Machine-readable JSON'
complete -c leaf -n '__leaf_sim_action snapshot' -s i -d 'Show interactive elements'
complete -c leaf -n '__leaf_sim_action snapshot' -l diff -d 'Show changes'
complete -c leaf -n '__leaf_sim_action info snapshot screenshot tap swipe scroll type fill key button wait apps launch open-url' -l device -x -d 'Choose a device'
