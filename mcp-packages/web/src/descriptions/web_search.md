Search the web using a search engine.

Usage:
- Provide a search query to find relevant web pages
- Returns results as a numbered Markdown list with titles, URLs, and text snippets
- At most the requested number of results is rendered, even if the backend returns more
- Each result's text is truncated to 500 characters
- Maximum search API response size: 4 MiB (enforced locally)
- No API key required

IMPORTANT:
- Results may be irrelevant or low quality — when factual accuracy matters, verify key claims against primary sources; not every result needs a second check
- If results don't contain the information you need, do NOT fabricate or guess values
- Consider using WebFetch to directly access a specific URL for accurate information

Parameters:
- query (required): Search keywords
- num_results (optional): Number of results, default 10, max 20