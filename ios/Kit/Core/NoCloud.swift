import Foundation

// Glide Cloud isn't part of the app. These two names are all that the shared files need of it.

/// CloudTypes.swift throws it.
public enum CloudError: Error { case invalid(String), decoding(String) }

/// Cloud/CloudPolicy.swift; no managed sessions here.
enum ManagedPermissions { static func effective(_ p: CloudPermissions) -> CloudPermissions { p } }
