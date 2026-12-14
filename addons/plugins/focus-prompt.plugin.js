/* flarecord
{
    "apiVersion": 1,
    "name": "Focus Prompt",
    "description": "Shows a quick reminder when you need a break from chat.",
    "author": "Flarecord",
    "settings": {
        "brief": { "label": "Use a brief reminder", "default": false }
    },
    "action": { "label": "Show reminder" }
}
*/
flarecord.registerAction(settings => settings.brief
    ? "Look away from the screen for a moment."
    : "Take a breath, relax your shoulders, and look away from the screen for a moment.");
