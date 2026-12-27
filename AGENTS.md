# Serve the app

Always start it with AI, this counts as my approval to use the ChatGPT plan behind pi.
Without AI, ranking, tags, the queue and the agent are missing or idle, which looks like lost features.

1. Check the login, exit code 0 means AI is available.
   Keep the output hidden, it is a live token:
   `pi auth print-bearer-token --provider openai --min-expiry 5m > /dev/null`
2. Start the app with the models and the `pi` key command from "Switch on the AI" in `README.md`.
   Variables that are already set win over these.
3. If AI is not available, start without it and open your answer with that:
   AI is off, the reason, and how to turn it on (`/login openai` in pi).
   Do the same when Unread shows "Ranking is paused".
