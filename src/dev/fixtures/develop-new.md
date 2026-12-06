## gh issue develop

Manage linked branches for an issue.

When `--name` is given, the branch is created with that name. If a branch
of that name already exists on the remote, the command fails and says so.
The base branch defaults to the repository's default branch.

### Examples

    $ gh issue develop 123 --name my-branch
    $ gh issue develop 123 --base develop --checkout
