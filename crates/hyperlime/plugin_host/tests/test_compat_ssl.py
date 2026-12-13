import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

import _hl_compat  # noqa: E402


class PatchSslTests(unittest.TestCase):
    def test_post_handshake_auth_is_assignable(self):
        import ssl

        _hl_compat.patch_ssl()
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        # Package Control does exactly this; it raised on LibreSSL builds.
        ctx.post_handshake_auth = True
        # The stdlib's own setters must keep working (no recursion).
        ctx.verify_mode = ssl.CERT_REQUIRED
        ctx.check_hostname = True
        ssl.create_default_context()

    def test_idempotent(self):
        _hl_compat.patch_ssl()
        _hl_compat.patch_ssl()


if __name__ == "__main__":
    unittest.main()
