import ReactDOM from "react-dom/client";
import App from "./App";
import "./app.css";

if (import.meta.env.PROD) {
  window.addEventListener("contextmenu", (e) => {
    const target = e.target as HTMLElement;
    if (!target.closest("input, textarea")) e.preventDefault();
  });
}

ReactDOM.createRoot(document.getElementById("root")!).render(<App />);
