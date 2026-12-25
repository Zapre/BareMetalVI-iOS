# Security policy

Report a weakness privately, through GitHub's own form: the **Security** tab of this repository, then **Report a vulnerability** ([direct link](../../security/advisories/new)). Please do not open a public issue or pull request for it. If the form is not there, private reporting has not been switched on yet. Then open an issue that says only that you have something to report, without what it is.

Say what is affected, how it can be shown, and which commit you looked at. Never send game files, a signing certificate or a key.

Worth knowing:

- Only the newest `main` is looked after. There are no releases.
- The app reads packs, settings and saves from its own folder and trusts them. Do not put files there that you did not make yourself.
- An offline build opens no connection to a PC. A build with the link talks to `tools/ios/transfer_server.py` in your private network, encrypted with a key that lies in your own work folder and inside the package. Give neither to anyone.
- A weakness in code that came from the original project concerns that project too. Report it there as well, in its own private form.
