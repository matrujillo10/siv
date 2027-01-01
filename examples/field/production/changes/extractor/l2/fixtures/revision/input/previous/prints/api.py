def caption(photo: dict[str, str | None]) -> str:
    title: str = photo["title"]  # type: ignore[assignment]
    return title
