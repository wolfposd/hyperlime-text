"""Interpreter quirks that plugins trip over, smoothed out before they load."""


def patch_ssl():
    """Make ``SSLContext.post_handshake_auth`` assignable on every build.

    Apple's ``/usr/bin/python3`` links LibreSSL, where ``hasattr(ctx,
    "post_handshake_auth")`` is true but assigning it raises AttributeError.
    Package Control guards with ``hasattr`` only, so its downloads all fail.
    Sublime's bundled Python has OpenSSL and never hits this; there the
    original class is left alone.
    """
    try:
        import ssl
    except ImportError:
        return
    try:
        ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT).post_handshake_auth = True
        return
    except AttributeError:
        pass
    except Exception:
        return

    # Patch the class in place: the stdlib's own ``super(SSLContext,
    # SSLContext)`` calls look the name up in the ssl module, so it must not
    # be replaced with a subclass.
    def getter(self):
        return False

    def setter(self, value):
        # TLS 1.3 post-handshake auth is unavailable here: accept and ignore.
        pass

    ssl.SSLContext.post_handshake_auth = property(getter, setter)
