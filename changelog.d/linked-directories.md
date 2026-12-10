### Security

- Retake now refuses a symbolic link to a directory inside the takes directory, including
  `_blobs`. Before, a recording could write files outside the takes directory through a
  link in the repository. The takes directory itself may still be a link. `retake check`
  reports such links as errors and exits 1.
