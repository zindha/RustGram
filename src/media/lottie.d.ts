declare module 'lottie-web/build/player/lottie_light_canvas' {
  import type { AnimationConfigWithData, AnimationItem } from 'lottie-web';
  // The context-only canvas mode is supported at runtime without a DOM container.
  const lottie: {
    loadAnimation(params: Omit<AnimationConfigWithData<'canvas'>, 'container'>): AnimationItem;
  };
  export default lottie;
}
