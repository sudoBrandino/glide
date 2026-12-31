"""Offline checks for the Python ML-KEM-768 reference adapter and shared NIST fixture."""
import hashlib
import json
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

if __package__:
    from . import glide_mlkem as kem
else:
    import glide_mlkem as kem

VECTOR = Path(__file__).resolve().parents[1] / "docs" / "mlkem768-vectors.json"


class MLKEM768Tests(unittest.TestCase):
    def test_nist_keygen(self):
        case = json.loads(VECTOR.read_text(encoding="utf-8"))
        self.assertEqual((case["revision"], case["mode"], case["parameterSet"], case["tgId"], case["tcId"]),
                         ("FIPS203", "keyGen", "ML-KEM-768", 2, 26))
        d, z, ek, dk = (bytes.fromhex(case[field]) for field in ("d", "z", "ek", "dk"))
        self.assertEqual(tuple(map(len, (d, z, ek, dk))), (32, 32, 1184, 2400))
        # Pin all four NIST fields. PyCA accepts the seed and does not export expanded dk.
        self.assertEqual(hashlib.sha256(d + z + ek + dk).hexdigest(),
                         "73a933781e7faee74fd09328179833cae7f339e797c433d55650ed640f06957e")
        private = kem.PrivateKey.from_seed(d + z)
        self.assertEqual(private.public_key(), ek)
        ciphertext, secret = kem.encapsulate(ek)
        self.assertEqual(private.decapsulate(ciphertext), secret)

    def test_fresh_keys_and_encapsulations(self):
        private = kem.PrivateKey.generate()
        public = private.public_key()
        self.assertEqual(len(public), 1184)
        self.assertNotEqual(public, kem.PrivateKey.generate().public_key())
        ciphertext, secret = kem.encapsulate(public)
        self.assertEqual((len(ciphertext), len(secret)), (1088, 32))
        self.assertEqual(private.decapsulate(ciphertext), secret)
        other_ciphertext, other_secret = kem.encapsulate(public)
        self.assertNotEqual(ciphertext, other_ciphertext)
        self.assertNotEqual(secret, other_secret)
        self.assertEqual(private.decapsulate(other_ciphertext), other_secret)

    def test_implicit_rejection(self):
        private = kem.PrivateKey.generate()
        ciphertext, secret = kem.encapsulate(private.public_key())
        altered = bytes([ciphertext[0] ^ 1]) + ciphertext[1:]
        rejected = private.decapsulate(altered)
        self.assertEqual(len(rejected), kem.SHARED_SECRET_LEN)
        self.assertNotEqual(rejected, secret)
        self.assertEqual(private.decapsulate(altered), rejected)
        self.assertNotEqual(kem.PrivateKey.generate().decapsulate(ciphertext), secret)

    def test_noncanonical_public_key(self):
        with self.assertRaisesRegex(ValueError, "invalid ML-KEM-768 public key"):
            kem.encapsulate(b"\xff" * 1184)

    def test_input_boundaries(self):
        private = kem.PrivateKey.generate()
        for operation, size in ((kem.PrivateKey.from_seed, 64), (kem.encapsulate, 1184),
                                (private.decapsulate, 1088)):
            for length in (0, size - 1, size + 1):
                with self.subTest(operation=operation.__name__, length=length):
                    with self.assertRaises(ValueError):
                        operation(bytes(length))
            with self.assertRaises(TypeError):
                operation("x" * size)

    def test_missing_provider_fails_on_use(self):
        with patch.dict(sys.modules, {"cryptography.hazmat.primitives.asymmetric": None}):
            with self.assertRaisesRegex(RuntimeError, "tools/requirements.txt"):
                kem.PrivateKey.generate()


if __name__ == "__main__":
    unittest.main()
