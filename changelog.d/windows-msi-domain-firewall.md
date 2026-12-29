### Fixed

- **Windows MSI installer:** gave the Domain-profile Windows Firewall rules distinct names (`Glide (Domain)` and `Glide (reverse connect, Domain)`) so they are no longer overwritten by the Private-profile rules during installation, and recognized the MSI's Private + Domain rule pair in Glide's firewall status check.
