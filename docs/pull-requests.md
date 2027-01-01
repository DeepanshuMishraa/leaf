# Pull requests and issues

```sh
leaf pr                    # your open PRs and issues
leaf pr 12
leaf pr owner/repo#12
```

Tabs for summary, timeline, comments, code and checks. Merge, approve, comment, close and re-run jobs from the terminal. On GitHub this needs `gh` signed in.

Descriptions and comments draw Mermaid diagrams from fenced `mermaid` code blocks when `bun` or `node` is installed, as the reader does. A diagram shows where a picture would: in the Timeline, press `e` to show a comment whole. A block that can't be drawn, or a terminal that can't draw pictures, keeps it as its source.

In Rex, the tab and session picker show the open pull request's state: a spinner while checks run, an error when one fails, blocked when it conflicts with or is behind its base, and done when it's ready to merge. leaf reads the pull request again every 10 seconds, so the state follows CI.

## GitLab

In a GitLab checkout, `leaf pr` lists the project's merge requests. It also lists the ones on that GitLab that you wrote, that wait for your review or that are assigned to you. A review you have answered leaves the open list. In a fork, the list is that of the `upstream` remote's project when there is one.

Outside a GitLab checkout, `leaf pr` lists GitHub, or Forgejo in a Forgejo checkout. To open a merge request from there, pass its link. Outside a Forgejo checkout you can also write `group/project!12` for a project on gitlab.com.

```sh
leaf pr 12
leaf pr 'group/project!12'
leaf pr https://gitlab.com/group/project/-/merge_requests/12
```

`leaf mr` is another name for `leaf pr`. Both do the same on every forge.

Quote a target with `!`, because some shells read it as history. For a self-hosted project outside its checkout, use the link.

Browse the summary, timeline, comments, diff, and checks. GitLab is read-only in Leaf, and its issues are not loaded. Press `o` to open the merge request in your browser.

Checks lists the jobs of the pipeline that GitLab shows for the newest commit, by stage, with the stages that need you first. It includes the jobs of child pipelines. A pipeline with more than 30 jobs shows the ones that failed, are running, or wait to be started. Each stage's other jobs are behind one row: press `enter` on it to open or close it, or `e` for all of them. A pipeline in another project is one row. Older attempts of a retried job are left out. A job that failed but is allowed to shows `!` and doesn't count as a failure. Press `enter` on a job to read its log, and `o` to open it in your browser. Logs need a sign-in, even in a public project. Leaf reads the last 8 MiB of a log, and follows it while the job runs. If a push starts a new pipeline, the log you have open stays, and Leaf follows it to its end. While jobs run, the list updates every few seconds.

Signed out, you see the project's list and public projects. Your own lists ask you to sign in, and so do private projects. Leaf uses `glab` when it's installed and signed in. Otherwise set `GITLAB_TOKEN` (or `GL_TOKEN`) to a token with `read_api`. For a self-hosted GitLab, set `GITLAB_HOST` to its name too: Leaf sends the token only to `gitlab.com` and the hosts in `GITLAB_HOST`. Separate several hosts with commas, and include the web port if it isn't 443, such as `gitlab.example.com:8443`.

Pictures uploaded to a private project load with the same sign-in. Videos don't: press `o` to watch them in your browser. On a self-hosted GitLab, pictures use the certificates your system trusts.

Leaf knows a host by itself when `gitlab` is one of its parts between dots, such as `gitlab.example.com`. For any other name, such as `gitlab-prod.example.com`, set `GITLAB_HOST` to that name. Leaf runs `glab` only for those hosts. A host with a port needs the token, because `glab` doesn't accept one. Leaf needs GitLab 17.4 or later.

## Forgejo

Forgejo does not require `gh`. In a Forgejo checkout, `leaf pr` lists that repository's pull requests and issues. `leaf pr 12` opens a pull request; a full `/pulls/12` or `/issues/12` link works from any folder. Browse the summary, timeline, comments and diff. Forgejo is read-only in Leaf, and its checks are not loaded yet. Press `o` to open the item in your browser.

Leaf recognizes `codeberg.org` without setup. For a self-hosted Forgejo, set `FORGEJO_HOST` to its HTTPS origin, including the port if needed. Installations under a URL subpath are not supported. HTTPS uses your system's trusted certificates. `FORGEJO_TOKEN` is optional for public repositories. For private repositories, set it to a token with `read:repository` and `read:issue` access. Leaf sends it only to the exact configured origin (or `https://codeberg.org` if `FORGEJO_HOST` is unset).

```sh
export FORGEJO_HOST=https://forge.example.org
leaf pr https://forge.example.org/owner/repo/pulls/12
leaf pr https://forge.example.org/owner/repo/issues/7
leaf diff https://forge.example.org/owner/repo/pulls/12
```

`leaf diff` and the Code tab try `fj` first, then the Forgejo API. `fj` can use its own login to fetch a diff, but the PR and issue pages use the API and don't read `fj`'s login.
