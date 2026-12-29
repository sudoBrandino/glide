### Fixed

- **Windows MSI installer:** upgrades now remove the previous version inside the new install's transaction (`Schedule="afterInstallInitialize"`), so an upgrade that fails or is cancelled halfway rolls back and restores the previous Glide instead of leaving Glide uninstalled.
