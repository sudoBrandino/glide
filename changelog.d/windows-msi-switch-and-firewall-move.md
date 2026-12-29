### Added

- **Windows app:** when you install the all-users Windows MSI over a per-user Glide copy, Glide hands over cleanly once no remote session is active, verifies that your existing settings and pairings load before keeping the switch (rolling back to the previous copy if anything fails), and cleans up old per-user shortcuts and binaries safely.
- **Windows app:** **Settings → This computer** now detects custom Windows Firewall rules from a previous per-user install and lets you review and move them to the installed `Glide.exe` without widening narrowed rules, while keeping those narrowed rules intact across **Repair** and future MSI upgrades.
