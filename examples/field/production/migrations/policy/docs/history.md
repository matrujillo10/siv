# Review the combined migration history

A head is a revision with no child. If two branches point back to the same
parent, check both changes for conflicts before creating a merge revision
with both heads as parents. The finding names each head so the reviewer can
locate both files. A separate rule checks for cycles, including components
with no heads at all.

One head cannot establish that the SQL applies cleanly. Test the upgrade
from each supported database version.
