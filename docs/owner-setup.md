# TasNote v0.1.0: what the owner must do

Claude cannot do these steps. Each step needs your Apple or AWS account.
Do them in this order. After each step, tell Claude "done: step N".

| Step | What | Blocks v0.1.0? |
|---|---|---|
| 1 | Notary credentials in the Keychain | Done (profile `tasnote-notary`, key `TYTMGPQPML`) |
| 2 | 7 GitHub secrets for the release workflow | Done |
| 3 | AWS user `tasnote-cli` and the profile `tasnote` | Done (bucket `tasnote-test-s3` in eu-west-1, real S3 test passed) |
| 4 | New Developer ID Application certificate | Not now. Do it before 2027-02-01 |
| 5 | App Store items | No |

---

## Step 1: Notary credentials (needed to notarize the DMG)

You need 3 values:

| Value | Where to get it |
|---|---|
| `.p8` key file | You already have 3 in `~`. Use one, for example `~/Butak_AuthKey_BQ6BCPFV6V.p8`. Or make a new key for TasNote (see below). |
| Key ID | The 10 characters in the file name. For `Butak_AuthKey_BQ6BCPFV6V.p8` it is `BQ6BCPFV6V`. |
| Issuer ID | A UUID. One value for your full team. See below. |

### Get the Issuer ID

1. Open https://appstoreconnect.apple.com and sign in.
2. Click **Users and Access**.
3. Click the **Integrations** tab. Then click **App Store Connect API** on the left.
4. Above the **Team Keys** list, find **Issuer ID**. Click **Copy**.
5. In the same list, find your key (for example `BQ6BCPFV6V`). Make sure that it is **Active** and that its access is **Developer**, **App Manager** or **Admin**.

### Optional: make a key only for TasNote

1. On the same page, click **+** (Generate API Key).
2. Name: `TasNote notary`. Access: **Developer**.
3. Click **Download API Key**. You can download it only one time. Move it to `~/TasNote_AuthKey_<KEYID>.p8`.

### Save the credentials

In Claude Code, type this (put in your values):

```
! xcrun notarytool store-credentials tasnote-notary --key ~/Butak_AuthKey_BQ6BCPFV6V.p8 --key-id BQ6BCPFV6V --issuer <Issuer ID>
```

The command tests the values, then saves them in the Keychain as `tasnote-notary`.
Claude uses only the name. Claude does not see the values.

---

## Step 2: GitHub secrets (needed for `release.yml` on the self-hosted runner)

| Secret | Value | How to get it |
|---|---|---|
| `DEVELOPER_ID_P12_BASE64` | The Developer ID certificate and its private key, as `.p12`, in base64 | See "Export the .p12" below |
| `DEVELOPER_ID_P12_PASSWORD` | The password you set when you export the `.p12` | You choose it |
| `KEYCHAIN_PASSWORD` | A random value. It protects the temporary keychain in CI | `openssl rand -base64 24` |
| `APP_STORE_CONNECT_API_KEY` | The `.p8` file from step 1, in base64 | `base64 -i ~/<file>.p8` |
| `APP_STORE_CONNECT_API_KEY_ID` | The Key ID from step 1 | Step 1 |
| `APP_STORE_CONNECT_API_ISSUER_ID` | The Issuer ID from step 1 | Step 1 |
| `SPARKLE_ED_PRIVATE_KEY` | The Sparkle EdDSA private key | `src/target/sparkle-2.9.0/bin/generate_keys --account tasnote -x <file>` |

### Export the .p12

1. Open **Keychain Access**. Select the **login** keychain and the **My Certificates** tab.
2. Find **Developer ID Application: Kuzar Kyzyrbek (B6NTZ99L69)**. Open the arrow: the private key must be below it.
3. Right-click the certificate. Click **Export**. Format: **Personal Information Exchange (.p12)**.
4. Save it as `~/Desktop/tasnote-devid.p12`. Set a strong password.

### Set the secrets

Type each line in Claude Code. `gh secret set` asks for the value when no file is given, so the value does not go into the shell history.

```
! base64 -i ~/Desktop/tasnote-devid.p12 | gh secret set DEVELOPER_ID_P12_BASE64 -R kkuzar/TasNote
! gh secret set DEVELOPER_ID_P12_PASSWORD -R kkuzar/TasNote
! openssl rand -base64 24 | gh secret set KEYCHAIN_PASSWORD -R kkuzar/TasNote
! base64 -i ~/Butak_AuthKey_BQ6BCPFV6V.p8 | gh secret set APP_STORE_CONNECT_API_KEY -R kkuzar/TasNote
! gh secret set APP_STORE_CONNECT_API_KEY_ID -R kkuzar/TasNote
! gh secret set APP_STORE_CONNECT_API_ISSUER_ID -R kkuzar/TasNote
! src/target/sparkle-2.9.0/bin/generate_keys --account tasnote -x ~/tasnote_sparkle_key && gh secret set SPARKLE_ED_PRIVATE_KEY -R kkuzar/TasNote < ~/tasnote_sparkle_key
```

Keep a copy of `~/tasnote_sparkle_key` in your password manager, then delete the file. If the Sparkle key is lost, installed apps cannot accept updates.

Then delete `~/Desktop/tasnote-devid.p12`.

To check (this shows names only): `! gh secret list -R kkuzar/TasNote`

---

## Step 3: AWS user for TasNote (needed for the real S3 test)

Do not use the `default` profile. It is the user `butak-cli`, which belongs to Butak.

1. Open the AWS console. Go to **IAM** → **Users** → **Create user**.
2. Name: `tasnote-cli`. Do not give it console access. Click **Next**, then **Create user**.
3. Open `tasnote-cli`. Click **Add permissions** → **Create inline policy** → **JSON**. Paste this:

   ```json
   {
     "Version": "2012-10-17",
     "Statement": [
       {
         "Sid": "TasNoteTestBucket",
         "Effect": "Allow",
         "Action": ["s3:CreateBucket", "s3:ListBucket", "s3:GetBucketLocation", "s3:PutBucketPublicAccessBlock"],
         "Resource": "arn:aws:s3:::tasnote-test-s3"
       },
       {
         "Sid": "TasNoteTestObjects",
         "Effect": "Allow",
         "Action": ["s3:GetObject", "s3:PutObject", "s3:DeleteObject"],
         "Resource": "arn:aws:s3:::tasnote-test-s3/*"
       }
     ]
   }
   ```

   Name the policy `tasnote-test-s3`. Click **Create policy**.
   This policy can touch only the bucket `tasnote-test-s3`.
4. Click **Security credentials** → **Create access key**. Use case: **Command Line Interface (CLI)**.
5. In Claude Code, type:

   ```
   ! aws configure --profile tasnote
   ```

   Paste the access key and the secret key. Region: `eu-west-1`. Output: `json`.

Claude then creates the bucket in eu-west-1, blocks all public access, and runs the real S3 test.

---

## Step 4: New Developer ID Application certificate (before 2027-02-01)

The current certificate expires on **2027-02-01**. Apps that were signed with a timestamp before that date continue to open. But you cannot sign new builds after it.

1. Open https://developer.apple.com/account/resources/certificates/list.
2. Click **+**. Select **Developer ID Application**. Click **Continue**.
3. Make a request file: open **Keychain Access** → **Keychain Access** menu → **Certificate Assistant** → **Request a Certificate From a Certificate Authority**. Enter your email, select **Saved to disk**.
4. Upload the request file. Download the certificate (`.cer`). Double-click it to add it to the login keychain.
5. Do "Export the .p12" in step 2 again. Then set `DEVELOPER_ID_P12_BASE64` and `DEVELOPER_ID_P12_PASSWORD` again.

---

## Step 5: App Store items (optional, does not block v0.1.0)

| Item | Where | What to do |
|---|---|---|
| Bundle ID | developer.apple.com → **Identifiers** → **+** → **App IDs** → **App** | Platform macOS. Explicit Bundle ID: `fi.kuzar.noterized.tasnote`. Description: `TasNote`. |
| App record | appstoreconnect.apple.com → **Apps** → **+** → **New App** | Platform macOS. Name `TasNote`. Bundle ID from above. SKU `tasnote`. |
| Provisioning profile | developer.apple.com → **Profiles** → **+** → **Mac App Store Connect** | Select the bundle ID and the **Apple Distribution** (or 3rd Party Mac Developer Application) certificate. Download it to `~/TasNote_AppStore.provisionprofile`. |
| Encryption answer | App Store Connect → the app → **App Information** → **App Encryption Documentation** | The app encrypts your notes for sync (XChaCha20-Poly1305, Argon2id). Apple usually counts encryption that only protects the user's own data as exempt. Answer the questions, then tell Claude the result, so it can set `ITSAppUsesNonExemptEncryption` in `Info.plist` to match. |

Then Claude runs:

```
STORE_PROFILE_PATH=~/TasNote_AppStore.provisionprofile scripts/package-store.sh --validate
```

---

## What Claude does after your steps

| After step | Claude does |
|---|---|
| 1 | Builds from `main`, signs, notarizes, staples, checks with `spctl`. Tags `v0.1.0` and makes the GitHub Release with the DMG. |
| 2 | Runs `release.yml` on the self-hosted runner `studio` to check that CI can release. |
| 3 | Creates `tasnote-test-s3` in eu-west-1 and runs the real S3 sync test. |
| 5 | Builds and validates the App Store `.pkg`. |
