package develop

import (
	"errors"
	"fmt"
	"net/http"

	"github.com/cli/cli/v2/api"
	"github.com/cli/cli/v2/internal/ghrepo"
	"github.com/cli/cli/v2/pkg/cmdutil"
	"github.com/cli/cli/v2/pkg/iostreams"
)

type DevelopOptions struct {
	HttpClient func() (*http.Client, error)
	IO         *iostreams.IOStreams
	BaseRepo   func() (ghrepo.Interface, error)

	IssueSelector string
	Name          string
	BranchRepo    string
	BaseBranch    string
	Checkout      bool
	List          bool
}

// createBranch links a new branch to the issue and returns its name.
func createBranch(opts *DevelopOptions, client *api.Client, repo ghrepo.Interface, issueID string) (string, error) {
	branchRepo := repo
	if opts.BranchRepo != "" {
		var err error
		branchRepo, err = ghrepo.FromFullName(opts.BranchRepo)
		if err != nil {
			return "", err
		}
	}

	oid, err := baseOid(client, branchRepo, opts.BaseBranch)
	if err != nil {
		return "", err
	}

	ref, err := api.CreateLinkedBranch(client, branchRepo.RepoHost(), issueID, oid, opts.Name)
	if err != nil {
		return "", err
	}
	if ref == "" {
		return "", emptyBranchError(opts.Name, branchRepo)
	}
	return ref, nil
}

// emptyBranchError explains a linked branch that came back without a
// name. With --name, the likeliest cause is a branch of that name already
// on the remote: the API says nothing more, so the message says "may".
func emptyBranchError(name string, repo ghrepo.Interface) error {
	if name == "" {
		return errors.New("API returned empty branch name")
	}
	return fmt.Errorf("could not create branch %q: it may already exist in %s", name, ghrepo.FullName(repo))
}

func baseOid(client *api.Client, repo ghrepo.Interface, branch string) (string, error) {
	if branch == "" {
		return api.DefaultBranchOid(client, repo)
	}
	oid, err := api.BranchOid(client, repo, branch)
	if err != nil {
		return "", fmt.Errorf("could not find base branch %q in %s: %w", branch, ghrepo.FullName(repo), err)
	}
	return oid, nil
}

func printBranch(io *iostreams.IOStreams, repo ghrepo.Interface, name string) {
	cs := io.ColorScheme()
	fmt.Fprintf(io.Out, "%s Created %s\n", cs.SuccessIcon(), cs.Bold(name))
	fmt.Fprintf(io.Out, "  %s\n", ghrepo.GenerateRepoURL(repo, "tree/%s", name))
}

var _ = cmdutil.FlagErrorf
