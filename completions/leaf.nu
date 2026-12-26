# Completions for leaf. Install: copy to a directory nushell autoloads, e.g.
#   cp completions/leaf.nu ($nu.user-autoload-dirs | first)
# or add `use /path/to/completions/leaf.nu *` to your config.nu.

def "nu-complete leaf refs" [] {
  ^git for-each-ref --format='%(refname:short)' refs/heads refs/remotes refs/tags
  | complete
  | get stdout
  | lines
}

def "nu-complete leaf types" [] {
  [md rst html txt]
}

def "nu-complete leaf font" [] {
  [list select reset]
}

def "nu-complete leaf skills" [] {
  [leaf leaf-plan leaf-review leaf-config leaf-sim leaf-design leaf-extensions]
}

def "nu-complete leaf extensions" [scope: string] {
  try {
    ^leaf extension list $scope --json | complete | get stdout | from json
    | where id =~ '^[a-z0-9][-a-z0-9_.]*$'
  } catch { [] }
}

def "nu-complete leaf installed" [] {
  nu-complete leaf extensions '--installed' | get id
}

def "nu-complete leaf available" [] {
  nu-complete leaf extensions '--offline' | get id
}

def "nu-complete leaf install" [] {
  let ids = nu-complete leaf extensions '--offline' | where kind != builtin or status == available | get id
  {completions: $ids, fallback: true}
}

def "nu-complete leaf run" [] {
  nu-complete leaf extensions '--installed'
  | where installed and enabled and kind == community
  | get id
}

def "nu-complete leaf profiles" [] {
  [standard reader custom]
}

def "nu-complete leaf looks" [] {
  [dither classic toggle]
}

def "nu-complete leaf bar modes" [] {
  [minimal full toggle]
}

def "nu-complete leaf switch" [] {
  [on off]
}

def "nu-complete leaf platforms" [] {
  [ios android]
}

def "nu-complete leaf voices" [] {
  [
    en-US-EmmaMultilingualNeural en-US-AriaNeural en-US-GuyNeural
    en-GB-SoniaNeural en-GB-RyanNeural en-AU-NatashaNeural en-IN-NeerjaNeural
  ]
}

# Nushell won't let leaf.nu declare an export with the same name as the module.
module leaf-root {
  def "nu-complete leaf commands" [] {
    let commands = try {
      ^leaf extension list --installed --json | complete | get stdout | from json
      | where installed and enabled and kind == community
      | get id
    } catch { [] }
    {completions: $commands, fallback: true}
  }

  # Read PDFs, office files, markdown, HTML, pictures and web articles in the terminal
  export extern "leaf" [
    target?: path@"nu-complete leaf commands"  # Community command, document or link
    ...args: string
    --help(-h)               # Show usage
  ]
}
export use leaf-root *

def "nu-complete leaf open" [] {
  {completions: [extensions], fallback: true}
}

# Read a PDF, office file, markdown file, HTML page, text file or web page
export extern "leaf open" [
  --browser                  # Open the file in leaf browser
  --reader                   # Open the file in the reader
  --database-url             # Open the PostgreSQL URL in DATABASE_URL
  --model                    # Open a local file as a 3D model on macOS or Linux
  --type: string@"nu-complete leaf types" # Read the file in this format, whatever its name
  --heading: string          # Start at a heading in a local Markdown file
  ...documents: path@"nu-complete leaf open"
]

export extern "leaf docs" [
  --here                     # Read in this pane
  project: string            # Project name or documentation URL
  ...topic: string
]

# Play a song from a link or found by name
export extern "leaf play" [
  ...song: path              # Link, words or audio file
]

# Review a diff
export extern "leaf diff" [
  --staged(-s)               # Staged changes
  --branch(-b)               # This branch against its base branch
  --inline(-i)               # One column, removed lines above added ones
  --base: string@"nu-complete leaf refs" # Compare against a base
  --range(-r): string        # Revision or revision range
  --patch: path              # Diff or patch file
  ...targets: path           # Path, revision or GitHub url
]

# Review, stage and commit changes in a Git worktree
export extern "leaf git" [
  worktree?: directory
]

# Print the worktree's changes
export extern "leaf git status" [
  --json                     # Include proposal hunk IDs in JSON
]

# Hand a finished task over for review
export extern "leaf git handoff" [
  task: string
  --reply-to: string         # Agent pane ID
  --checks: string           # Reported checks
  --message: string          # Suggested commit message
]

# Suggest commits from a JSON proposal on stdin
export extern "leaf git propose" []

# Pull requests and issues that concern you
export extern "leaf pr" [
  ...targets: string         # Pull request, merge request or issue link
]

# Pull requests and issues that concern you
export extern "leaf mr" [
  ...targets: string         # Pull request, merge request or issue link
]

# Review a plan block by block and send a verdict
export extern "leaf plan" [
  --wait                     # Block until the review is sent and print it
  --print                    # Print the review instead of sending it to the agent
  --reply-to: string         # Send into this Rex block
  --result: path             # Write the review to this file
  --title: string            # Name shown for the plan
  plan?: path
]

# Review changes file by file and send a verdict
export extern "leaf review" [
  --wait                     # Block until the review is sent and print it
  --print                    # Print the review instead of sending it to the agent
  --reply-to: string         # Send into this Rex block
  --result: path             # Write the review to this file
  --staged(-s)               # Staged changes
  --branch(-b)               # This branch against its base branch
  --inline(-i)               # One column, removed lines above added ones
  --base: string@"nu-complete leaf refs" # Compare against a base
  --range(-r): string        # Revision or revision range
  --patch: path              # Diff or patch file
  ...targets: path           # Path, revision or GitHub url
]

# Set up agents, skills and plan review hooks
export extern "leaf agent" []

# Set up agents and plan review hooks
export extern "leaf agent setup" [
  --yes(-y)                  # Write without asking
  --dry-run(-n)              # Show what would change without writing
]

# Print one skill for agents that take a file
export extern "leaf agent skill" [
  name?: string@"nu-complete leaf skills"
]

# Manage built-in and community extensions
export extern "leaf extension" []

export extern "leaf extension manage" []

export extern "leaf extension cleanup" []

export extern "leaf extension list" [
  --installed                # Only installed extensions
  --json                     # Machine-readable JSON
  --offline                  # Use only local data
  --repair                   # Replace a damaged catalog with a verified download
]

export extern "leaf extension info" [
  id: string@"nu-complete leaf available"
  --offline
]

export extern "leaf extension install" [
  source: directory@"nu-complete leaf install" # Extension ID or local directory
  --yes                      # Install without prompting
]

export extern "leaf extension run" [
  id?: string@"nu-complete leaf run"
  ...args: string
]

export extern "leaf extension disable" [
  id: string@"nu-complete leaf installed"
]

export extern "leaf extension enable" [
  id: string@"nu-complete leaf installed"
]

export extern "leaf extension remove" [
  id: string@"nu-complete leaf installed"
]

export extern "leaf extension update" [
  id: string@"nu-complete leaf installed"
  --yes                      # Update without prompting
]

export extern "leaf extension rollback" [
  id: string@"nu-complete leaf installed"
]

export extern "leaf extension profile" [
  profile?: string@"nu-complete leaf profiles"
]

export extern "leaf extension check" [
  directory: directory
]

# Show where settings live, check them, or print examples
export extern "leaf config" []

# Print where settings live
export extern "leaf config path" []

# Check that settings read
export extern "leaf config check" []

# Print every key table at its defaults
export extern "leaf config keys" []

# Print an example [translate] table
export extern "leaf config translate" []

# Open Terminal Browser in this pane
export extern "leaf browser" [
  --webkit                   # Use the built-in WebKit browser on macOS
  --overlay                  # Float a WebKit window over the Rex pane instead
  address?: string           # Address to open
]

# The built-in WebKit address bar
export extern "leaf browser bar" [
  mode?: string@"nu-complete leaf bar modes"
]

# Offer to install Terminal Browser
export extern "leaf browser setup" []

# Open and drive iOS and Android simulators
export extern "leaf sim" []

# Download the selected platform's models
export extern "leaf sim install" [
  --platform: string@"nu-complete leaf platforms" # Download models for this platform
  --yes(-y)                  # Install without prompting
]

# List installed iOS and Android simulators
export extern "leaf sim list" [
  --json                     # Machine-readable JSON
]

# Show a simulator in this pane
export extern "leaf sim open" [
  --overlay                  # Use a floating window
  --2d                       # Show a flat screen
  --stay-awake(-w)           # Keep the Android device awake
  --turn-screen-off(-S)      # Turn the Android device screen off
  --screen-off-timeout: int  # Android screen timeout in seconds
  --power-off-on-close       # Turn the Android device screen off on close
  --scrcpy-arg: string       # Pass key=value to scrcpy
  device?: string            # Device ID
]

# Show the device and its screen size
export extern "leaf sim info" [
  --device: string           # Choose a device
]

# List the screen's elements
export extern "leaf sim snapshot" [
  --device: string           # Choose a device
  --interactive(-i)          # Show interactive elements
  --diff                     # Show changes
]

# Save the screen
export extern "leaf sim screenshot" [
  --device: string           # Choose a device
  file?: path                # PNG file
]

# Tap an element or a point
export extern "leaf sim tap" [
  --device: string           # Choose a device
  ...args: string
]

# Swipe between two points
export extern "leaf sim swipe" [
  --device: string           # Choose a device
  ...args: string
]

# Scroll the screen or an element
export extern "leaf sim scroll" [
  --device: string           # Choose a device
  ...args: string
]

# Type on the simulator's keyboard
export extern "leaf sim type" [
  --device: string           # Choose a device
  ...args: string
]

# Clear a field and type in it
export extern "leaf sim fill" [
  --device: string           # Choose a device
  ...args: string
]

# Press a key or chord
export extern "leaf sim key" [
  --device: string           # Choose a device
  ...args: string
]

# Press a device button
export extern "leaf sim button" [
  --device: string           # Choose a device
  ...args: string
]

# Wait for text to appear
export extern "leaf sim wait" [
  --device: string           # Choose a device
  ...args: string
]

# List installed apps
export extern "leaf sim apps" [
  --device: string           # Choose a device
]

# Start an installed app
export extern "leaf sim launch" [
  --device: string           # Choose a device
  ...args: string
]

# Open a link or deep link
export extern "leaf sim open-url" [
  --device: string           # Choose a device
  ...args: string
]

# Show simulator usage
export extern "leaf sim help" []

# Open and check .leaf designs on a canvas
export extern "leaf design" [
  design?: path
]

# Start a design
export extern "leaf design new" [
  design: path
  --title: string            # The design title
]

# List artboards, tokens and problems
export extern "leaf design check" [
  design: path
]

# Outline an artboard's layers
export extern "leaf design tree" [
  design: path
  artboard?: string
]

# Print the comments written on the canvas
export extern "leaf design comments" [
  design: path
  --json                     # Machine-readable JSON
]

# Save artboards as PNG
export extern "leaf design shot" [
  design: path
  artboard?: string
  -o: path                   # PNG file
  --canvas                   # The whole canvas
  --light                    # Light theme
  --dark                     # Dark theme
]

# Draw on a whiteboard with the agent
export extern "leaf board" [
  --export: path             # Save the board as a picture
  board?: path
]

# Draw on a whiteboard with the agent
export extern "leaf whiteboard" [
  --export: path             # Save the board as a picture
  board?: path
]

# List saved diff comments
export extern "leaf comments" [
  --json                     # Machine-readable JSON
]

# Ask an open agent about selected text
export extern "leaf ask" [
  --title: string            # Document name quoted in the prompt
  --question: string         # Question to send with the selection
]

# Add or remove the Rex command palette actions
export extern "leaf rex" []

# Add the Rex command palette actions
export extern "leaf rex install" []

# Remove the Rex command palette actions
export extern "leaf rex uninstall" []

# Open Markdown clicked in Rex in Leaf
export extern "leaf rex links" [
  state?: string@"nu-complete leaf switch"
]

# Show or set the voice that reads aloud
export extern "leaf voice" [
  voice?: string@"nu-complete leaf voices"
]

# Pick a voice from every voice there is
export extern "leaf voices" []

# Choose a reader font
export extern "leaf font" [
  --pick                     # Show each font in open readers as you move to it
  action?: string@"nu-complete leaf font"
  font?: string              # Font family or ID
]

# Pick the installed agent questions go to
export extern "leaf agents" []

# Show or switch the dithered look
export extern "leaf ui" [
  look?: string@"nu-complete leaf looks"
]

# Print the installed version
export extern "leaf version" []

# Install the newest release
export extern "leaf upgrade" [
  --check                    # Only say if there is a newer release
]

# Install the newest release
export extern "leaf update" [
  --check                    # Only say if there is a newer release
]

# Open the sponsor page in the browser
export extern "leaf sponsor" []

# Show everyone who sponsors leaf
export extern "leaf sponsors" []
