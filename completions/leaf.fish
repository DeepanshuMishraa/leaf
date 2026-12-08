# Completions for leaf. Install: ln -s (pwd)/completions/leaf.fish ~/.config/fish/completions/
complete -c leaf -f
complete -c leaf -n __fish_use_subcommand -a open -d 'Read a PDF, office file, markdown file, HTML page, text file or web page'
# Any text file opens too, so every file is offered.
complete -c leaf -n '__fish_seen_subcommand_from open' -F
complete -c leaf -n '__fish_seen_subcommand_from open' -l database-url -d 'Open the PostgreSQL URL in DATABASE_URL'
complete -c leaf -n '__fish_seen_subcommand_from open' -l model -d 'Open a local file as a 3D model on macOS or Linux'
complete -c leaf -n '__fish_seen_subcommand_from open' -l type -x -a 'md rst html txt' -d 'Read the file in this format, whatever its name'
complete -c leaf -n __fish_use_subcommand -a diff -d 'Review a diff'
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
complete -c leaf -n __fish_use_subcommand -a browser -d 'Open a WebKit browser drawn in this terminal'
complete -c leaf -n '__fish_seen_subcommand_from browser' -l overlay -d 'Float a WebKit window over the Rex pane instead'
complete -c leaf -n '__fish_seen_subcommand_from browser' -a bar -d 'The overlay address bar'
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
complete -c leaf -n __fish_use_subcommand -a 'board whiteboard' -d 'Draw on a whiteboard with the agent'
complete -c leaf -n '__fish_use_subcommand; or __fish_seen_subcommand_from board whiteboard' -F -a '(__fish_complete_suffix .excalidraw)'
complete -c leaf -n '__fish_seen_subcommand_from board whiteboard' -l export -r -F -a '(__fish_complete_suffix .png; __fish_complete_suffix .svg)' -d 'Save the board as a picture'
complete -c leaf -n __fish_use_subcommand -a comments -d 'List saved diff comments'
complete -c leaf -n '__fish_seen_subcommand_from comments' -l json -d 'Machine-readable JSON'

complete -c leaf -n __fish_use_subcommand -a app -d 'Preview and drive a macOS app window in Rex'
complete -c leaf -n '__fish_seen_subcommand_from app; and not __fish_seen_subcommand_from open list snapshot tap fill screenshot relaunch help' -a 'open list snapshot tap fill screenshot relaunch help'
complete -c leaf -n '__fish_seen_subcommand_from app; and __fish_seen_subcommand_from open' -l build -x -d 'Run a build command'
complete -c leaf -n '__fish_seen_subcommand_from app; and __fish_seen_subcommand_from open' -l watch -r -a '(__fish_complete_directories)' -d 'Watch a source folder'
complete -c leaf -n '__fish_seen_subcommand_from app; and __fish_seen_subcommand_from snapshot' -s i -d 'Show interactive elements'
complete -c leaf -n '__fish_seen_subcommand_from app; and __fish_seen_subcommand_from snapshot' -l diff -d 'Show changes'
complete -c leaf -n '__fish_seen_subcommand_from app; and __fish_seen_subcommand_from snapshot tap fill screenshot relaunch' -l pane -x -d 'Choose a preview pane'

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
complete -c leaf -n '__leaf_sim_action list' -l json -d 'Machine-readable JSON'
complete -c leaf -n '__leaf_sim_action snapshot' -s i -d 'Show interactive elements'
complete -c leaf -n '__leaf_sim_action snapshot' -l diff -d 'Show changes'
complete -c leaf -n '__leaf_sim_action info snapshot screenshot tap swipe scroll type fill key button wait apps launch open-url' -l device -x -d 'Choose a device'
