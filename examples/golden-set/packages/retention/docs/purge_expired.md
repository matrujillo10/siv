# Cover expired files with a purge job

Every `StoredFile` marked `ExpiredRetention` needs at least one incoming `PurgeJob.purges` edge. Files marked `Active` fall outside the rule.

Check the reported file's lifecycle status, the job's selection criteria and the projected relationship. Add the file to a purge job if needed. The model establishes coverage by a job. Confirm successful execution separately.
