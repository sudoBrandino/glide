"""ML-KEM-768 for the Python reference tools. Run python3 tools/test_glide_mlkem.py.

Install the wheels pinned in tools/requirements.txt to use this module's operations.
Only PyCA performs key generation, key validation, encapsulation and decapsulation.
"""

PUBLIC_KEY_LEN = 1184
CIPHERTEXT_LEN = 1088
SHARED_SECRET_LEN = 32
SEED_LEN = 64


def _provider():
    # Other reference tools can still import this module on older installations.
    try:
        from cryptography.hazmat.primitives.asymmetric import mlkem
    except ImportError as exc:
        raise RuntimeError("ML-KEM-768 requires the cryptography wheel in tools/requirements.txt") from exc
    return mlkem


def _check_input(name, data, size):
    if not isinstance(data, bytes):
        raise TypeError(f"ML-KEM-768 {name} must be bytes")
    if len(data) != size:
        raise ValueError(f"ML-KEM-768 {name} must be {size} bytes")


class PrivateKey:
    """Use a fresh private key for each exchange."""

    def __init__(self, key):
        self._key = key

    @classmethod
    def generate(cls) -> "PrivateKey":
        return cls(_provider().MLKEM768PrivateKey.generate())

    @classmethod
    def from_seed(cls, seed: bytes) -> "PrivateKey":
        """Reproduce a test vector from its public d || z seed."""
        _check_input("seed", seed, SEED_LEN)
        return cls(_provider().MLKEM768PrivateKey.from_seed_bytes(seed))

    def public_key(self) -> bytes:
        return self._key.public_key().public_bytes_raw()

    def decapsulate(self, ciphertext: bytes) -> bytes:
        """Full-size invalid ciphertexts also yield a secret. Authenticate before accepting it."""
        _check_input("ciphertext", ciphertext, CIPHERTEXT_LEN)
        return self._key.decapsulate(ciphertext)


def encapsulate(public_key: bytes) -> tuple[bytes, bytes]:
    """Return (ciphertext, shared secret) for a raw ML-KEM-768 public key."""
    _check_input("public key", public_key, PUBLIC_KEY_LEN)
    try:
        key = _provider().MLKEM768PublicKey.from_public_bytes(public_key)
    except ValueError as exc:
        # PyCA can report a length error even for a noncanonical key of the right size.
        raise ValueError("invalid ML-KEM-768 public key") from exc
    shared_secret, ciphertext = key.encapsulate()
    return ciphertext, shared_secret
