# Completions for leaf. Install: ln -s (pwd)/completions/leaf.fish ~/.config/fish/completions/
complete -c leaf -f
complete -c leaf -n __fish_use_subcommand -a open -d 'Read a PDF, office file, markdown file, HTML page, text file or web page'
# Any text file opens too, so every file is offered.
complete -c leaf -n '__fish_seen_subcommand_from open' -F
complete -c leaf -n '__fish_seen_subcommand_from open' -l database-url -d 'Open the PostgreSQL URL in DATABASE_URL'
complete -c leaf -n '__fish_seen_subcommand_from open' -l model -d 'Open a local file as a 3D model on macOS or Linux'
complete -c leaf -n '__fish_seen_subcommand_from open' -l type -x -a 'md rst html txt' -d 'Read the file in this format, whatever its name'
complete -c leaf -n __fish_use_subcommand -a docs -d 'Read documentation by name, topic or URL'
complete -c leaf -n '__fish_seen_subcommand_from docs' -l here -d 'Read in this pane'
complete -c leaf -n __fish_use_subcommand -a diff -d 'Review a diff'
complete -c leaf -n __fish_use_subcommand -a git -d 'Review, stage and commit changes in a Git worktree'
complete -c leaf -n '__fish_seen_subcommand_from git; and not __fish_seen_subcommand_from status handoff propose' -a 'status handoff propose (__fish_complete_directories)'
complete -c leaf -n '__fish_seen_subcommand_from git; and __fish_seen_subcommand_from status' -l json -d 'Include proposal hunk IDs in JSON'
complete -c leaf -n '__fish_seen_subcommand_from git; and __fish_seen_subcommand_from handoff' -l reply-to -x -d 'Agent pane ID'
complete -c leaf -n '__fish_seen_subcommand_from git; and __fish_seen_subcommand_from handoff' -l checks -x -d 'Reported checks'
complete -c leaf -n '__fish_seen_subcommand_from git; and __fish_seen_subcommand_from handoff' -l message -x -d 'Suggested commit message'
complete -c leaf -n '__fish_seen_subcommand_from diff' -s s -l staged -d 'Staged changes'
complete -c leaf -n '__fish_seen_subcommand_from diff' -s b -l branch -d 'This branch against its base branch'
complete -c leaf -n '__fish_seen_subcommand_from diff' -l base -x -a '(__fish_git_branches)' -d 'Compare against a base'
complete -c leaf -n '__fish_seen_subcommand_from diff' -s r -l range -x -d 'Revision or revision range'
complete -c leaf -n '__fish_seen_subcommand_from diff' -l patch -r -a '(__fish_complete_suffix .diff .patch)' -d 'Diff or patch file'
complete -c leaf -n '__fish_seen_subcommand_from diff' -s i -l inline -d 'One column, removed lines above added ones'
complete -c leaf -n '__fish_seen_subcommand_from diff' -a '(__fish_complete_suffix .diff .patch)' -d 'Diff or patch file'
complete -c leaf -n __fish_use_subcommand -a pr -d 'Pull requests and issues that concern you'
complete -c leaf -n __fish_use_subcommand -a plan -d 'Review a plan block by block and send a verdict'
complete -c leaf -n '__fish_seen_subcommand_from plan' -a '(__fish_complete_suffix .md .markdown)'
complete -c leaf -n '__fish_seen_subcommand_from plan review' -l wait -d 'Block until the review is sent and print it'
complete -c leaf -n '__fish_seen_subcommand_from plan review' -l print -d 'Print the review instead of sending it'
complete -c leaf -n '__fish_seen_subcommand_from plan review' -l reply-to -x -d 'Send into this Rex block'
complete -c leaf -n '__fish_seen_subcommand_from plan review' -l result -r -d 'Write the review to this file'
complete -c leaf -n '__fish_seen_subcommand_from plan' -l title -x -d 'Name shown for the plan'
complete -c leaf -n __fish_use_subcommand -a review -d 'Review changes file by file and send a verdict'
complete -c leaf -n '__fish_seen_subcommand_from review' -s s -l staged -d 'Staged changes'
complete -c leaf -n '__fish_seen_subcommand_from review' -s b -l branch -d 'This branch against its base branch'
complete -c leaf -n '__fish_seen_subcommand_from review' -l base -x -a '(__fish_git_branches)' -d 'Compare against a base'
complete -c leaf -n '__fish_seen_subcommand_from review' -s r -l range -x -d 'Revision or revision range'
complete -c leaf -n '__fish_seen_subcommand_from review' -l patch -r -a '(__fish_complete_suffix .diff .patch)' -d 'Diff or patch file'
complete -c leaf -n '__fish_seen_subcommand_from review' -s i -l inline -d 'One column, removed lines above added ones'
complete -c leaf -n __fish_use_subcommand -a agent -d 'Set up agents, skills and plan review hooks'
complete -c leaf -n '__fish_seen_subcommand_from agent; and not __fish_seen_subcommand_from setup skill' -a 'setup skill' -d 'Agent setup'
complete -c leaf -n '__fish_seen_subcommand_from agent; and __fish_seen_subcommand_from setup' -l yes -s y -d 'Write without asking'
complete -c leaf -n '__fish_seen_subcommand_from agent; and __fish_seen_subcommand_from setup' -l dry-run -s n -d 'Show what would change without writing'
complete -c leaf -n '__fish_seen_subcommand_from agent; and __fish_seen_subcommand_from skill' -a 'leaf leaf-plan leaf-review' -d 'Skill'
complete -c leaf -n __fish_use_subcommand -a browser -d 'Open Terminal Browser in this pane'
complete -c leaf -n '__fish_seen_subcommand_from browser' -l webkit -d 'Use the built-in WebKit browser on macOS'
complete -c leaf -n '__fish_seen_subcommand_from browser' -l overlay -d 'Float a WebKit window over the Rex pane instead'
complete -c leaf -n '__fish_seen_subcommand_from browser' -a bar -d 'The built-in WebKit address bar'
complete -c leaf -n '__fish_seen_subcommand_from browser' -a setup -d 'Offer to install Terminal Browser'
complete -c leaf -n __fish_use_subcommand -a ask -d 'Ask an open agent about selected text'
complete -c leaf -n '__fish_seen_subcommand_from ask' -l title -x -d 'Document name quoted in the prompt'
complete -c leaf -n '__fish_seen_subcommand_from ask' -l question -x -d 'Question to send with the selection'
complete -c leaf -n __fish_use_subcommand -a rex -d 'Add or remove the Rex command palette actions'
complete -c leaf -n '__fish_seen_subcommand_from rex plugin' -a 'install uninstall links' -d 'Rex plugin'
complete -c leaf -n '__fish_seen_subcommand_from links' -a 'on off' -d 'Open Markdown clicked in Rex in Leaf'
complete -c leaf -n __fish_use_subcommand -a agents -d 'Pick the installed agent questions go to'
complete -c leaf -n __fish_use_subcommand -a font -d 'Choose a reader font'
complete -c leaf -n '__fish_seen_subcommand_from font; and not __fish_seen_subcommand_from list select reset --pick' -a 'list select reset --pick'
complete -c leaf -n __fish_use_subcommand -a play -d 'Play a song from a link or found by name'
complete -c leaf -n '__fish_seen_subcommand_from play' -F -d 'Link, words or audio file'
complete -c leaf -n __fish_use_subcommand -a voice -d 'Show or set the voice that reads aloud'
complete -c leaf -n '__fish_seen_subcommand_from voice' -a 'en-US-EmmaMultilingualNeural en-US-AriaNeural en-US-GuyNeural en-GB-SoniaNeural en-GB-RyanNeural en-AU-NatashaNeural en-IN-NeerjaNeural' -d 'Voice'
complete -c leaf -n __fish_use_subcommand -a design -d 'Open and check .leaf designs on a canvas'
complete -c leaf -n '__fish_seen_subcommand_from design; and not __fish_seen_subcommand_from new check tree comments shot' -a 'new check tree comments shot'
complete -c leaf -n '__fish_seen_subcommand_from design' -F -a '(__fish_complete_suffix .leaf)'
complete -c leaf -n '__fish_seen_subcommand_from design; and __fish_seen_subcommand_from new' -l title -r -d 'The design title'
complete -c leaf -n '__fish_seen_subcommand_from design; and __fish_seen_subcommand_from comments' -l json -d 'Machine-readable JSON'
complete -c leaf -n '__fish_seen_subcommand_from design; and __fish_seen_subcommand_from shot' -s o -r -F -d 'PNG file'
complete -c leaf -n '__fish_seen_subcommand_from design; and __fish_seen_subcommand_from shot' -l canvas -d 'The whole canvas'
complete -c leaf -n '__fish_seen_subcommand_from design; and __fish_seen_subcommand_from shot' -l light -d 'Light theme'
complete -c leaf -n '__fish_seen_subcommand_from design; and __fish_seen_subcommand_from shot' -l dark -d 'Dark theme'
complete -c leaf -n __fish_use_subcommand -a 'board whiteboard' -d 'Draw on a whiteboard with the agent'
complete -c leaf -n '__fish_use_subcommand; or __fish_seen_subcommand_from board whiteboard' -F -a '(__fish_complete_suffix .excalidraw)'
complete -c leaf -n '__fish_seen_subcommand_from board whiteboard' -l export -r -F -a '(__fish_complete_suffix .png; __fish_complete_suffix .svg)' -d 'Save the board as a picture'
complete -c leaf -n __fish_use_subcommand -a comments -d 'List saved diff comments'
complete -c leaf -n '__fish_seen_subcommand_from comments' -l json -d 'Machine-readable JSON'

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
complete -c leaf -n '__leaf_sim_action list' -l json -d 'Machine-readable JSON'
complete -c leaf -n '__leaf_sim_action snapshot' -s i -d 'Show interactive elements'
complete -c leaf -n '__leaf_sim_action snapshot' -l diff -d 'Show changes'
complete -c leaf -n '__leaf_sim_action info snapshot screenshot tap swipe scroll type fill key button wait apps launch open-url' -l device -x -d 'Choose a device'
