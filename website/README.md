# Website redirect stub

The full marketing site and guides live in **[rgctl-website](https://github.com/rgctl/rgctl-website)** at **https://rgctl.io/**.

This directory is a **GitHub Pages redirect** for the legacy project site `https://rgctl.github.io/rgctl/`:

| File | Role |
|------|------|
| `index.html` | Redirect `/rgctl/` → `https://rgctl.io/` (path-, query-, and hash-preserving) |
| `404.html` | Same redirect for deep links GitHub Pages cannot resolve directly |
| `install.sh` | Warns that this legacy URL is deprecated, then runs `https://rgctl.io/install.sh` |
| `llms.txt` | Points LLM clients at the canonical website, repository, and installer |
| `.nojekyll` | Disables GitHub Pages Jekyll processing |

Deploy: [`.github/workflows/website.yml`](../.github/workflows/website.yml) uploads this folder as the GitHub Pages artifact.
