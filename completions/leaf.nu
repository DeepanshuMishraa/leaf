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
  [leaf leaf-plan leaf-review]
}

def "nu-complete leaf voices" [] {
  [
    en-US-EmmaMultilingualNeural en-US-AriaNeural en-US-GuyNeural
    en-GB-SoniaNeural en-GB-RyanNeural en-AU-NatashaNeural en-IN-NeerjaNeural
  ]
}

# Read PDFs, office files, markdown, HTML, pictures and web articles in the terminal
export extern "leaf" [
  ...documents: path         # Documents or links to open
  --help(-h)                 # Show usage
]

# Read a PDF, office file, markdown file, HTML page, text file or web page
export extern "leaf open" [
  --database-url             # Open the PostgreSQL URL in DATABASE_URL
  --model                    # Open a local file as a 3D model on macOS or Linux
  --type: string@"nu-complete leaf types" # Read the file in this format, whatever its name
  ...documents: path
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

# Pull requests and issues that concern you
export extern "leaf pr" [
  ...targets: string         # Pull request or issue link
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

# Open Terminal Browser in this pane
export extern "leaf browser" [
  --webkit                   # Use the built-in WebKit browser on macOS
  --overlay                  # Float a WebKit window over the Rex pane instead
  address?: string           # Address to open
]

# The built-in WebKit address bar
export extern "leaf browser bar" []

# Offer to install Terminal Browser
export extern "leaf browser setup" []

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
