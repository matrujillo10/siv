def caption(photo: dict[str, str | None], *, uppercase: bool = False) -> str:
    title: str = photo["title"]  # type: ignore[assignment]
    return title.upper() if uppercase else title
